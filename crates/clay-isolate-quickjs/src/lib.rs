//! `clay-isolate-quickjs`: the QuickJS backend for `clay_core::Isolate`
//! (PLAN.md Phase 1, steps 1.1–1.4; invariants I1, I2, I4).
//!
//! # Security model (1.1)
//!
//! Guest JavaScript gets **no ambient authority**: one fresh `Runtime` +
//! `Context::custom` per generation and never `Context::full`. No
//! `std`/`os` modules, no filesystem or network loaders, no timers and
//! no `fetch` are installed. The guest-visible `eval` and `Function`
//! globals are deleted before any guest code runs (the `Eval`
//! intrinsic must still be installed for the *host*-side module
//! machinery — QuickJS gates `JS_EvalInternal`, used by
//! `Module::declare`/`eval`, on it; it does not by itself install the
//! JS-visible bindings, which come from the base objects and are
//! removed here). The module loader serves **only** modules in the
//! composed `ModuleStack`; see [`StackResolver`] for the specifier
//! rules.
//!
//! # Effects (1.2)
//!
//! Each module (layer) gets its own null-prototype, `Object.freeze`d
//! `effects` object containing only that layer's grants. Entry points
//! are `export default function main(input, effects)`; imported helper
//! modules receive an `effects` object by being passed one explicitly.
//! `effects.<name>(input)` converts the argument to JSON, calls
//! `EffectTable::call` with the layer's [`CapabilitySet`] and the
//! grant's constraint bound in Rust (JS cannot present a different
//! constraint), and returns the handler's JSON result. Effect-table
//! errors (capability denied, budget exhausted, …) are thrown into JS
//! as `Error`s with the clay-core message.
//!
//! Capability sets are configured on the isolate, keyed by module id,
//! for direct `load` use. The Phase 2 `Runtime` instead derives each
//! layer's effective set (slot grants ∩ overlay declarations ∩
//! registered effects) and passes it authoritatively via
//! `Isolate::load_with_layer_capabilities`; within a plain `load`, a
//! module with no configured set falls back to the composed stack's
//! layer grants when no default set is configured:
//!
//! ```
//! use std::sync::Arc;
//! use clay_core::{
//!     CapabilitySet, EffectTable, Generation, Isolate, Module, ModuleId, ResourceLimits, Slot,
//!     Base,
//! };
//! use clay_isolate_quickjs::QuickJsIsolate;
//! use serde_json::json;
//!
//! let main = ModuleId::new("main").unwrap();
//! let base = Base::new(vec![Slot::new(
//!     main.clone(),
//!     Module::js(main.clone(), "export default function main(input, effects) { return input + 1; }"),
//!     json!(null),
//!     json!(null),
//!     vec![],
//!     100,
//! )
//! .unwrap()]).unwrap();
//! let stack = Arc::new(clay_core::compose(&base, &[]).unwrap());
//! let isolate = QuickJsIsolate::new().with_capabilities(CapabilitySet::empty());
//! let generation = isolate
//!     .load(stack, EffectTable::new(100), ResourceLimits::default())
//!     .unwrap();
//! assert_eq!(generation.invoke(&main, json!(41)).unwrap(), json!(42));
//! ```
//!
//! # Resource limits (1.3)
//!
//! `memory_bytes` → `Runtime::set_memory_limit` (0 = unlimited, per
//! rquickjs), `wall_time` → the runtime interrupt handler checked
//! against a per-load/per-invoke deadline (0 = no deadline),
//! `max_effect_calls` → a per-invoke counter in this crate *in
//! addition to* the `EffectTable`'s own (immutable) budget, which the
//! caller normally constructs from the same limit. Both are enforced;
//! the effective budget is the smaller of the two. The JS stack size
//! is capped via `set_max_stack_size`.
//!
//! # Generations (1.4)
//!
//! [`Isolate::load`] evaluates the whole stack in a fresh runtime and
//! context and returns a handle only on success; on failure it returns
//! `Error::LoadFailed` and yields no handle, leaving any previously
//! loaded generation untouched. [`Generation::inflight`] is tracked
//! with an RAII guard: a generation stays valid while calls run on it
//! and is freed once its last in-flight call finishes and every
//! `Arc` handle is dropped. Invocations on one generation are
//! serialized (QuickJS runtimes are single-threaded); effect handlers
//! must not re-enter the same generation.
//!
//! Entry points are synchronous: returning a promise/thenable from
//! `main` is an invoke error, and top-level `await` that never settles
//! fails the load. Values cross the boundary as JSON; JS `undefined`
//! (including a missing return value) converts to JSON `null`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use clay_core::{
    CapabilitySet, EffectTable, Error, Generation, GenerationId, Isolate, Language, ModuleId,
    ModuleStack, ResourceLimits, Result,
};
use rquickjs::context::intrinsic::{
    DOMException, Date, Eval, Json, MapSet, Promise, Proxy, RegExp, RegExpCompiler, TypedArrays,
    WeakRef,
};
use rquickjs::loader::{ImportAttributes, Loader, Resolver};
use rquickjs::{Context, Ctx, Error as JsError, FromJs, Function, Module, Object, Runtime, Value};
use serde_json::Value as JsonValue;

/// Intrinsics installed in every generation context: the standard set
/// except `Performance`. `Eval` is included only because QuickJS
/// gates the host-side `JS_EvalInternal` (used by rquickjs module
/// declaration/evaluation) on it; the JS-visible `eval`/`Function`
/// globals (installed by the base objects) are deleted by
/// `neutralize_ambient_globals` before any guest code runs. Never
/// `Context::full`.
type Intrinsics = (
    Date,
    Eval,
    RegExpCompiler,
    RegExp,
    Json,
    Proxy,
    MapSet,
    TypedArrays,
    Promise,
    WeakRef,
    DOMException,
);

/// Cap on the guest JS call stack (bytes), via `set_max_stack_size`.
const MAX_STACK_SIZE: usize = 256 * 1024;

/// Ambient globals deleted from every fresh context if present.
const AMBIENT_GLOBALS: &[&str] = &[
    "eval",
    "Function",
    "fetch",
    "setTimeout",
    "setInterval",
    "setImmediate",
    "clearTimeout",
    "clearInterval",
    "require",
    "std",
    "os",
    "process",
    "console",
    "Buffer",
    "global",
    "module",
    "exports",
    "__dirname",
    "__filename",
    "XMLHttpRequest",
    "WebSocket",
    "Deno",
    "Bun",
];

/// QuickJS isolate backend. Configure per-module capability sets at
/// construction; `load` then mints one frozen `effects` object per
/// module from its (snapshot) capability set.
pub struct QuickJsIsolate {
    default_capabilities: CapabilitySet,
    module_capabilities: HashMap<ModuleId, CapabilitySet>,
    next_generation: AtomicU64,
}

impl QuickJsIsolate {
    /// An isolate whose modules start with no capabilities.
    pub fn new() -> Self {
        Self {
            default_capabilities: CapabilitySet::empty(),
            module_capabilities: HashMap::new(),
            next_generation: AtomicU64::new(0),
        }
    }

    /// Default capability set for every module without an override.
    pub fn with_capabilities(mut self, capabilities: CapabilitySet) -> Self {
        self.default_capabilities = capabilities;
        self
    }

    /// Capability set for one module (its layer), overriding the
    /// default. The module's frozen `effects` object (and the caller
    /// identity presented to `EffectTable::call`) comes from this set.
    pub fn with_module_capabilities(
        mut self,
        module: ModuleId,
        capabilities: CapabilitySet,
    ) -> Self {
        self.module_capabilities.insert(module, capabilities);
        self
    }

    /// The capability set in effect for `module` (override or default).
    pub fn capabilities_for(&self, module: &ModuleId) -> &CapabilitySet {
        self.module_capabilities
            .get(module)
            .unwrap_or(&self.default_capabilities)
    }

    /// Resolve one module's layer capability set for a load.
    ///
    /// Precedence: an explicit per-layer map (the `Runtime` path,
    /// authoritative) → a per-module set configured on this isolate →
    /// the composed stack's layer grants (slot ∩ overlay-declared,
    /// filtered to registered effects) when no default set is
    /// configured → the default set.
    fn resolve_layer_capabilities(
        &self,
        module: &ModuleId,
        stack: &ModuleStack,
        effects: &EffectTable,
        override_capabilities: Option<&BTreeMap<ModuleId, CapabilitySet>>,
    ) -> CapabilitySet {
        if let Some(map) = override_capabilities {
            return map.get(module).cloned().unwrap_or_default();
        }
        if self.module_capabilities.contains_key(module) {
            return self.capabilities_for(module).clone();
        }
        if self.default_capabilities.is_empty() {
            if let Some(grants) = stack.layer_grants(module) {
                return CapabilitySet::from_registered_grants(grants, effects);
            }
        }
        self.default_capabilities.clone()
    }
}

impl Default for QuickJsIsolate {
    fn default() -> Self {
        Self::new()
    }
}

/// Alias matching the `QuickJS` spelling.
pub type QuickJSIsolate = QuickJsIsolate;

/// Shared wall-time deadline consulted by the runtime interrupt
/// handler (I3 resource budgets). One per generation; `load` arms it
/// for the evaluation phase and each `invoke` re-arms it.
struct DeadlineState {
    deadline: Mutex<Option<Instant>>,
    tripped: AtomicBool,
}

impl DeadlineState {
    fn new() -> Self {
        Self {
            deadline: Mutex::new(None),
            tripped: AtomicBool::new(false),
        }
    }

    fn arm(&self, wall_time: Duration) {
        self.tripped.store(false, Ordering::SeqCst);
        let deadline = if wall_time.is_zero() {
            None
        } else {
            Some(Instant::now() + wall_time)
        };
        *self.lock_deadline() = deadline;
    }

    fn clear(&self) {
        *self.lock_deadline() = None;
    }

    fn expired(&self) -> bool {
        match *self.lock_deadline() {
            Some(deadline) => Instant::now() >= deadline,
            None => false,
        }
    }

    fn tripped(&self) -> bool {
        self.tripped.load(Ordering::SeqCst)
    }

    fn lock_deadline(&self) -> MutexGuard<'_, Option<Instant>> {
        self.deadline
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// The module-specifier rules (1.1). A specifier is accepted only if it
/// names a module in the composed stack, either exactly by module id
/// (`"helper"`, `"observation/json-ld"`) or relative (`"./helper"`
/// resolved against the importing module's directory). Everything
/// else is rejected with a reason: any scheme (`node:`, `file:`,
/// `http(s):`, `clay:prev`, `data:`, … — v0.0.1 has no `clay:prev`),
/// absolute paths, backslashes, `..` segments, `.ts`-family
/// extensions, query/fragment suffixes, empty segments, and any bare
/// or relative name that is not a stack module (`"fs"`, `"./missing"`).
fn resolve_specifier(
    base: &str,
    name: &str,
    ids: &HashSet<String>,
) -> std::result::Result<String, String> {
    fn reject(name: &str, reason: &str) -> String {
        format!("module specifier '{name}' rejected: {reason}")
    }

    if name.is_empty() {
        return Err(reject(name, "empty specifier"));
    }
    if name.contains('?') || name.contains('#') {
        return Err(reject(name, "contains '?' or '#'"));
    }
    if name.contains(':') {
        return Err(reject(
            name,
            "schemes are not allowed (no node:, file:, http(s):, data: or clay:prev in v0.0.1)",
        ));
    }
    if name.starts_with('/') || name.contains('\\') {
        return Err(reject(
            name,
            "absolute paths and backslashes are not allowed",
        ));
    }
    if name.ends_with(".ts")
        || name.ends_with(".tsx")
        || name.ends_with(".mts")
        || name.ends_with(".cts")
    {
        return Err(reject(
            name,
            "TypeScript modules are not loaded in the isolate; author ES2020 JS",
        ));
    }
    if name.split('/').any(|segment| segment == "..") {
        return Err(reject(name, "'..' segments are not allowed"));
    }

    let candidate = match name.strip_prefix("./") {
        Some(rest) => {
            if rest.is_empty() || rest.split('/').any(|s| s.is_empty()) {
                return Err(reject(name, "empty segment in relative specifier"));
            }
            let dir = base.rsplit_once('/').map(|(dir, _)| dir).unwrap_or("");
            let joined = if dir.is_empty() {
                rest.to_string()
            } else {
                format!("{dir}/{rest}")
            };
            joined
                .split('/')
                .filter(|segment| *segment != ".")
                .collect::<Vec<_>>()
                .join("/")
        }
        None => name.to_string(),
    };

    if candidate.split('/').any(|s| s.is_empty()) {
        return Err(reject(name, "empty path segment"));
    }
    if ids.contains(&candidate) {
        Ok(candidate)
    } else {
        Err(reject(
            name,
            "not a module in the composed stack (bare specifiers and external modules are rejected)",
        ))
    }
}

/// Resolver serving only composed-stack modules (see
/// [`resolve_specifier`]).
struct StackResolver {
    ids: Arc<HashSet<String>>,
}

impl Resolver for StackResolver {
    fn resolve<'js>(
        &mut self,
        _ctx: &Ctx<'js>,
        base: &str,
        name: &str,
        attributes: Option<ImportAttributes<'js>>,
    ) -> rquickjs::Result<String> {
        if let Some(attributes) = &attributes {
            if let Ok(Some(kind)) = attributes.get_type() {
                return Err(JsError::new_resolving_message(
                    base,
                    name,
                    format!("import attributes are not supported (type '{kind}')"),
                ));
            }
        }
        match resolve_specifier(base, name, &self.ids) {
            Ok(resolved) => Ok(resolved),
            Err(reason) => Err(JsError::new_resolving_message(base, name, reason)),
        }
    }
}

/// Loader serving module sources from the composed stack only.
/// Defense in depth behind the resolver: an unknown name is a load
/// error, never a host filesystem read.
struct StackLoader {
    sources: Arc<BTreeMap<String, String>>,
}

impl Loader for StackLoader {
    fn load<'js>(
        &mut self,
        ctx: &Ctx<'js>,
        name: &str,
        _attributes: Option<ImportAttributes<'js>>,
    ) -> rquickjs::Result<Module<'js>> {
        match self.sources.get(name) {
            Some(source) => Module::declare(ctx.clone(), name, source.clone()),
            None => Err(JsError::new_loading_message(
                name,
                "module is not in the composed stack",
            )),
        }
    }
}

/// Extract a human-readable message from a caught JS exception value.
fn value_message<'js>(ctx: &Ctx<'js>, value: &Value<'js>) -> String {
    if let Some(object) = value.as_object() {
        if let Ok(message) = object.get::<_, Option<String>>("message") {
            if let Some(message) = message.filter(|m| !m.is_empty()) {
                return message;
            }
        }
    }
    if let Ok(Some(stringified)) = ctx.json_stringify(value.clone()) {
        if let Ok(text) = stringified.to_string() {
            if text != "null" && !text.is_empty() {
                return text;
            }
        }
    }
    match value.type_of() {
        rquickjs::Type::Undefined => "undefined".to_string(),
        rquickjs::Type::Null => "null".to_string(),
        other => format!("{other:?} exception"),
    }
}

/// Message for a failed rquickjs call, unwrapping JS exceptions via
/// `Ctx::catch` (which clears the pending exception).
fn error_message(ctx: &Ctx<'_>, error: &JsError) -> String {
    match error {
        JsError::Exception if ctx.has_exception() => value_message(ctx, &ctx.catch()),
        _ => error.to_string(),
    }
}

/// Convert a JS value to JSON (`undefined`/functions → `null`, per
/// `JSON.stringify` semantics at the clay JSON boundary).
fn js_to_json<'js>(ctx: &Ctx<'js>, value: &Value<'js>) -> std::result::Result<JsonValue, String> {
    match ctx.json_stringify(value.clone()) {
        Ok(Some(text)) => {
            let text = text
                .to_string()
                .map_err(|error| error_message(ctx, &error))?;
            serde_json::from_str(&text)
                .map_err(|error| format!("guest value is not valid JSON: {error}"))
        }
        Ok(None) => Ok(JsonValue::Null),
        Err(error) => Err(error_message(ctx, &error)),
    }
}

/// Convert a serde JSON value into a JS value in `ctx`.
fn json_to_js<'js>(ctx: &Ctx<'js>, value: &JsonValue) -> std::result::Result<Value<'js>, String> {
    let text = serde_json::to_string(value).map_err(|error| error.to_string())?;
    ctx.json_parse(text)
        .map_err(|error| error_message(ctx, &error))
}

/// Create the JS function backing one `effects.<name>` property.
/// A named helper (rather than an inline closure) so the closure's
/// `Ctx`/`Value` lifetimes unify on `'js`.
#[allow(clippy::too_many_arguments)]
fn make_effect_function<'js>(
    ctx: &Ctx<'js>,
    caller: CapabilitySet,
    table: EffectTable,
    effect_name: clay_core::EffectName,
    constraint: JsonValue,
    call_counter: Arc<AtomicUsize>,
    max_effect_calls: usize,
) -> std::result::Result<Function<'js>, String> {
    let function_name = effect_name.as_str().to_string();
    let function = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, input: Value<'js>| -> rquickjs::Result<Value<'js>> {
            let input_json = match js_to_json(&ctx, &input) {
                Ok(value) => value,
                Err(message) => {
                    return Err(rquickjs::Exception::throw_message(&ctx, &message));
                }
            };
            // Isolate-level per-invoke budget (1.3), on top of the
            // EffectTable's own budget enforced inside `call`.
            if call_counter.fetch_add(1, Ordering::SeqCst) >= max_effect_calls {
                return Err(rquickjs::Exception::throw_message(
                    &ctx,
                    &format!("effect call budget exhausted (limit {max_effect_calls})"),
                ));
            }
            match table.call(&caller, &effect_name, &constraint, input_json) {
                Ok(output) => match json_to_js(&ctx, &output) {
                    Ok(value) => Ok(value),
                    Err(message) => Err(rquickjs::Exception::throw_message(&ctx, &message)),
                },
                Err(error) => Err(rquickjs::Exception::throw_message(&ctx, &error.to_string())),
            }
        },
    )
    .map_err(|error| error_message(ctx, &error))?;
    function
        .set_name(function_name.as_str())
        .map_err(|error| error_message(ctx, &error))?;
    Ok(function)
}

/// Build one layer's frozen effects object (1.2): null prototype,
/// only this layer's grants, `Object.freeze`d. Each effect function
/// captures the layer's capability set and its grant constraint, and
/// routes every call through `EffectTable::call`.
fn build_effects<'js>(
    ctx: &Ctx<'js>,
    capabilities: &CapabilitySet,
    table: &EffectTable,
    call_counter: &Arc<AtomicUsize>,
    max_effect_calls: usize,
) -> std::result::Result<Object<'js>, String> {
    let effects =
        Object::new_proto(ctx.clone(), None).map_err(|error| error_message(ctx, &error))?;

    let mut seen: HashSet<String> = HashSet::new();
    for grant in capabilities.grants() {
        // First grant per effect wins; EffectTable::grant_for also
        // returns the first, so the presented constraint matches it.
        if !seen.insert(grant.effect.as_str().to_string()) {
            continue;
        }
        let function = make_effect_function(
            ctx,
            capabilities.clone(),
            table.clone(),
            grant.effect.clone(),
            grant.constraint.clone(),
            Arc::clone(call_counter),
            max_effect_calls,
        )?;
        effects
            .set(grant.effect.as_str(), function)
            .map_err(|error| error_message(ctx, &error))?;
    }

    let object_constructor: Object<'_> = ctx
        .globals()
        .get("Object")
        .map_err(|error| error_message(ctx, &error))?;
    let freeze: Function<'_> = object_constructor
        .get("freeze")
        .map_err(|error| error_message(ctx, &error))?;
    freeze
        .call::<_, Value<'_>>((effects.clone(),))
        .map_err(|error| error_message(ctx, &error))?;

    Ok(effects)
}

/// Delete ambient globals a base context provides (1.1), notably the
/// `eval` and `Function` bindings installed by QuickJS base objects.
/// Runs before any guest module is declared or evaluated.
fn neutralize_ambient_globals(ctx: &Ctx<'_>) {
    let globals = ctx.globals();
    for name in AMBIENT_GLOBALS {
        let present = globals.contains_key(*name).unwrap_or(false);
        if present && ctx.globals().remove(*name).is_err() {
            let _ = globals.set(*name, rquickjs::Undefined);
        }
    }
}

/// Run pending promise jobs, mapping a job failure to a message.
fn drain_jobs(ctx: &Ctx<'_>) -> std::result::Result<(), String> {
    match ctx.drain_jobs() {
        Ok(()) => Ok(()),
        Err(job_error) => {
            let message = match job_error.into_value(ctx) {
                Ok(value) => value_message(ctx, &value),
                Err(error) => error_message(ctx, &error),
            };
            Err(format!("guest job threw: {message}"))
        }
    }
}

/// JS-side state of one generation: just the context (which owns the
/// runtime). Namespaces are re-acquired per invoke via
/// `Module::import` and effects objects are minted per invoke, so no
/// `Persistent` JS values are stored across threads.
struct GenerationInner {
    context: Context,
}

struct QuickJsGeneration {
    id: GenerationId,
    entries: Arc<HashSet<ModuleId>>,
    capabilities: Arc<HashMap<ModuleId, CapabilitySet>>,
    effects_table: EffectTable,
    limits: ResourceLimits,
    inner: Mutex<GenerationInner>,
    inflight: AtomicUsize,
    call_counter: Arc<AtomicUsize>,
    deadline: Arc<DeadlineState>,
}

struct InflightGuard<'a>(&'a AtomicUsize);

impl Drop for InflightGuard<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl QuickJsGeneration {
    fn lock_inner(&self) -> MutexGuard<'_, GenerationInner> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl Generation for QuickJsGeneration {
    fn id(&self) -> GenerationId {
        self.id
    }

    fn invoke(&self, entry: &ModuleId, input: JsonValue) -> Result<JsonValue> {
        if !self.entries.contains(entry) {
            return Err(Error::ModuleNotFound(entry.clone()));
        }
        self.inflight.fetch_add(1, Ordering::SeqCst);
        let _guard = InflightGuard(&self.inflight);

        let inner = self.lock_inner();
        self.call_counter.store(0, Ordering::SeqCst);
        self.deadline.arm(self.limits.wall_time);

        let entry_name = entry.to_string();
        let result = inner.context.with(|ctx| -> std::result::Result<JsonValue, String> {
            let namespace: Object<'_> = Module::import(&ctx, entry.as_str())
                .map_err(|error| error_message(&ctx, &error))?
                .finish()
                .map_err(|error| error_message(&ctx, &error))?;
            let default: Value<'_> = namespace
                .get("default")
                .map_err(|error| error_message(&ctx, &error))?;
            if default.is_undefined() {
                return Err(format!(
                    "module '{entry_name}' has no default export (entry point is `export default function main(input, effects)`)"
                ));
            }
            let main_function = Function::from_js(&ctx, default).map_err(|_| {
                format!("default export of module '{entry_name}' is not a function")
            })?;
            let layer_capabilities = self
                .capabilities
                .get(entry)
                .expect("capabilities snapshotted for every stack module");
            let effects = build_effects(
                &ctx,
                layer_capabilities,
                &self.effects_table,
                &self.call_counter,
                self.limits.max_effect_calls,
            )?;
            let input_js = json_to_js(&ctx, &input)?;
            let output: Value<'_> = main_function
                .call((input_js, effects))
                .map_err(|error| error_message(&ctx, &error))?;
            drain_jobs(&ctx)?;
            if let Some(object) = output.as_object() {
                // `as_object` returns the object for object values and
                // `None` otherwise (checked below via get on objects
                // only); a thenable result means an async entry.
                if let Ok(then) = object.get::<_, Value<'_>>("then") {
                    if then.is_function() {
                        return Err(format!(
                            "entry point of module '{entry_name}' returned a promise; async entries are not supported in v0.0.1"
                        ));
                    }
                }
            }
            js_to_json(&ctx, &output)
        });

        let tripped = self.deadline.tripped();
        self.deadline.clear();
        drop(inner);

        match result {
            Ok(value) => Ok(value),
            Err(message) if tripped => Err(Error::InvokeFailed(format!(
                "wall-time limit ({:?}) exceeded during invoke of '{entry}': {message}",
                self.limits.wall_time
            ))),
            Err(message) => Err(Error::InvokeFailed(message)),
        }
    }

    fn inflight(&self) -> usize {
        self.inflight.load(Ordering::SeqCst)
    }
}

impl QuickJsIsolate {
    fn load_inner(
        &self,
        stack: Arc<ModuleStack>,
        effects: EffectTable,
        limits: ResourceLimits,
        override_capabilities: Option<&BTreeMap<ModuleId, CapabilitySet>>,
    ) -> Result<Arc<dyn Generation>> {
        let modules: Vec<(ModuleId, (String, CapabilitySet))> = stack
            .modules()
            .iter()
            .map(|(id, module)| {
                debug_assert_eq!(module.language, Language::Js);
                let capabilities =
                    self.resolve_layer_capabilities(id, &stack, &effects, override_capabilities);
                (id.clone(), (module.source.clone(), capabilities))
            })
            .collect();

        let sources: Arc<BTreeMap<String, String>> = Arc::new(
            modules
                .iter()
                .map(|(id, (source, _))| (id.as_str().to_string(), source.clone()))
                .collect(),
        );
        let ids: Arc<HashSet<String>> = Arc::new(sources.keys().cloned().collect());
        let entries: Arc<HashSet<ModuleId>> =
            Arc::new(modules.iter().map(|(id, _)| id.clone()).collect());

        let deadline = Arc::new(DeadlineState::new());
        let call_counter = Arc::new(AtomicUsize::new(0));

        let runtime = Runtime::new().map_err(|error| {
            Error::LoadFailed(format!("failed to create QuickJS runtime: {error}"))
        })?;
        runtime.set_memory_limit(usize::try_from(limits.memory_bytes).unwrap_or(usize::MAX));
        runtime.set_max_stack_size(MAX_STACK_SIZE);
        runtime.set_loader(
            StackResolver {
                ids: Arc::clone(&ids),
            },
            StackLoader {
                sources: Arc::clone(&sources),
            },
        );
        {
            let handler_state = Arc::clone(&deadline);
            runtime.set_interrupt_handler(Some(Box::new(move || {
                if handler_state.expired() {
                    handler_state.tripped.store(true, Ordering::SeqCst);
                    true
                } else {
                    false
                }
            })));
        }

        deadline.arm(limits.wall_time);
        let context = Context::custom::<Intrinsics>(&runtime).map_err(|error| {
            Error::LoadFailed(format!("failed to create QuickJS context: {error}"))
        });

        let loaded = context.and_then(|context| {
            let evaluated = context.with(|ctx| -> std::result::Result<GenerationInner, String> {
                neutralize_ambient_globals(&ctx);

                // Declare (compile) every module first, then evaluate
                // each one: a syntax error anywhere fails the load
                // before any module's top-level code has run.
                let mut declared = Vec::with_capacity(modules.len());
                for (id, (source, _capabilities)) in &modules {
                    let module = Module::declare(ctx.clone(), id.as_str(), source.clone())
                        .map_err(|error| {
                            format!("module '{id}': {}", error_message(&ctx, &error))
                        })?;
                    declared.push((id.clone(), module));
                }

                for (id, module) in declared {
                    let (_evaluated, promise) = module.eval().map_err(|error| {
                        format!("module '{id}': {}", error_message(&ctx, &error))
                    })?;
                    promise.finish::<Value<'_>>().map_err(|error| match error {
                        JsError::WouldBlock => format!(
                            "module '{id}': evaluation did not settle (top-level await pending?)"
                        ),
                        other => format!("module '{id}': {}", error_message(&ctx, &other)),
                    })?;
                }
                drain_jobs(&ctx)?;

                Ok(GenerationInner {
                    context: context.clone(),
                })
            });
            match evaluated {
                Ok(inner) => Ok(inner),
                Err(message) => Err(Error::LoadFailed(message)),
            }
        });

        let tripped = deadline.tripped();
        deadline.clear();

        let inner = match loaded {
            Ok(inner) => inner,
            Err(Error::LoadFailed(message)) if tripped => {
                return Err(Error::LoadFailed(format!(
                    "wall-time limit ({:?}) exceeded while evaluating the stack: {message}",
                    limits.wall_time
                )));
            }
            Err(error) => return Err(error),
        };

        let capabilities: Arc<HashMap<ModuleId, CapabilitySet>> = Arc::new(
            modules
                .iter()
                .map(|(id, (_source, caps))| (id.clone(), caps.clone()))
                .collect(),
        );
        let id = GenerationId(self.next_generation.fetch_add(1, Ordering::SeqCst) + 1);
        Ok(Arc::new(QuickJsGeneration {
            id,
            entries,
            capabilities,
            effects_table: effects,
            limits,
            inner: Mutex::new(inner),
            inflight: AtomicUsize::new(0),
            call_counter,
            deadline,
        }))
    }
}

impl Isolate for QuickJsIsolate {
    fn load(
        &self,
        stack: Arc<ModuleStack>,
        effects: EffectTable,
        limits: ResourceLimits,
    ) -> Result<Arc<dyn Generation>> {
        self.load_inner(stack, effects, limits, None)
    }

    fn load_with_layer_capabilities(
        &self,
        stack: Arc<ModuleStack>,
        effects: EffectTable,
        limits: ResourceLimits,
        layer_capabilities: &BTreeMap<ModuleId, CapabilitySet>,
    ) -> Result<Arc<dyn Generation>> {
        self.load_inner(stack, effects, limits, Some(layer_capabilities))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(names: &[&str]) -> HashSet<String> {
        names.iter().map(|name| (*name).to_string()).collect()
    }

    #[test]
    fn resolver_accepts_exact_and_relative_stack_modules() {
        let stack = ids(&["main", "helper", "obs/main", "obs/util"]);
        assert_eq!(
            resolve_specifier("main", "helper", &stack).unwrap(),
            "helper"
        );
        assert_eq!(
            resolve_specifier("main", "./helper", &stack).unwrap(),
            "helper"
        );
        assert_eq!(
            resolve_specifier("obs/main", "./util", &stack).unwrap(),
            "obs/util"
        );
        assert_eq!(
            resolve_specifier("obs/main", "obs/util", &stack).unwrap(),
            "obs/util"
        );
        assert_eq!(
            resolve_specifier("main", "./obs/util", &stack).unwrap(),
            "obs/util"
        );
    }

    #[test]
    fn resolver_rejects_everything_else() {
        let stack = ids(&["main", "helper"]);
        for specifier in [
            "fs",
            "node:fs",
            "node:path",
            "file:///etc/passwd",
            "http://example.com/x.js",
            "https://example.com/x.js",
            "data:text/javascript,export default 1",
            "clay:prev",
            "/abs/path",
            "../x",
            "./../x",
            "a/../b",
            "./helper.ts",
            "helper.ts",
            "./x.tsx",
            "./missing",
            "bare-package",
            "./",
            "",
            "./a//b",
            "a?query",
        ] {
            let result = resolve_specifier("main", specifier, &stack);
            assert!(
                result.is_err(),
                "expected {specifier:?} to be rejected, got {result:?}"
            );
        }
    }
}
