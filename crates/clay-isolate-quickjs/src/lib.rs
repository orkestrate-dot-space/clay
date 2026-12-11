//! `clay-isolate-quickjs`: the QuickJS backend for `clay_core::Isolate`
//! (PLAN.md Phase 1, steps 1.1–1.4; invariants I1, I2, I4).
//!
//! # Security model (1.1)
//!
//! Guest JavaScript gets **no ambient authority**: one fresh
//! `AsyncRuntime` + `AsyncContext::custom` per instance and never
//! `AsyncContext::full`. No `std`/`os` modules, no filesystem or
//! network loaders, no timers and no `fetch` are installed. The
//! guest-visible `eval` and `Function` globals are deleted before
//! any guest code runs (the `Eval` intrinsic must still be installed
//! for the *host*-side module machinery — QuickJS gates
//! `JS_EvalInternal`, used by `Module::declare`/`eval`, on it; it
//! does not by itself install the JS-visible bindings, which come
//! from the base objects and are removed here). The module loader
//! serves **only** modules in the composed `ModuleStack`; see
//! [`StackResolver`] for the specifier rules.
//!
//! # Effects (1.2, async in A1)
//!
//! Each module (layer) gets its own null-prototype, `Object.freeze`d
//! `effects` object containing only that layer's grants. Entry points
//! are `export default function main(input, effects)` (synchronous)
//! or `export default async function main(input, effects)`; imported
//! helper modules receive an `effects` object by being passed one
//! explicitly. `effects.<name>(input)` is an async JS function (an
//! rquickjs `Async` function): it converts the argument to JSON,
//! awaits `EffectTable::call` with the layer's [`CapabilitySet`] and
//! the grant's constraint bound in Rust (JS cannot present a
//! different constraint), and resolves with the handler's JSON
//! result — so `await effects.<name>(...)` and
//! `Promise.all([...])` work natively and concurrent effect calls
//! run concurrently. Effect-table errors (capability denied, budget
//! exhausted, handler failure) reject the returned promise, thrown
//! into JS as `Error`s with the clay-core message at the `await`.
//! A synchronous `main` may also `return effects.<name>(...)`: the
//! host awaits a promise/thenable result either way.
//!
//! Capability sets are configured on the isolate, keyed by module id,
//! for direct `load` use (applied to the head layer serving that id).
//! The `Runtime` instead derives each layer's effective set (slot
//! grants ∩ overlay declarations ∩ registered effects) and passes it
//! authoritatively, keyed by layer VM name, via
//! `Isolate::load_with_layer_capabilities`; within a plain `load`, a
//! layer with no configured set falls back to that layer's grants in
//! the composed stack when no default set is configured.
//!
//! # Overlay stacking (`clay:prev`, A2)
//!
//! Each slot is an explicit chain (base → optional replaces →
//! extends…). Every layer is declared under a unique internal VM
//! name (`clay:base/<slot>`, `clay:layer/<overlay>@<version>/<slot>`)
//! that guest code cannot import (guest specifiers containing `:`
//! are rejected, except the exact `clay:prev`). An extends layer's
//! slot module may `import prev from "clay:prev"`; the resolver maps
//! it, per importing layer, to a synthetic wrapper module whose
//! default export is the 1-argument `prev(input)` bound to the
//! previous layer's default export and that layer's *own* frozen
//! effects object (handed over per invoke through a host-only
//! registry module guest code cannot import). Base, replaces and
//! helper modules importing `clay:prev` fail the load. Raw layers are
//! never directly importable by guest code.
//!
//! # Cross-slot calls (`clay:slot/<slot>`, A3)
//!
//! Any slot or helper layer may `import fn from "clay:slot/<slot>"`;
//! the resolver maps it to a synthetic wrapper bound to that slot's
//! *head* layer (a slot id that does not exist in the composed stack
//! fails the load). The import is capability-checked (I2): every
//! *reachable* grant of the target slot — the union of effective
//! grants across **all** layers in its chain, so a zero-grant
//! `extends` head on a privileged base still reaches the base grants
//! (via `clay:prev`) — must be held exact-match by the importing
//! layer's own effective grants, or the load fails. (`clay:prev`
//! imports are exempt: they bind the previous layer under that
//! layer's own grants.) Per invoke the host binds, through the same
//! guest-unreachable registry, keyed by layer/wrapper VM name: the
//! head layer's own frozen effects object and Rust validator
//! functions compiled from the slot's schemas. The wrapper validates
//! the input against the target slot's input schema, calls the head
//! layer with the head's effects (never the caller's — keying by VM
//! name keeps nested and `Promise.all` cross-slot calls from mixing
//! effects), and validates the result against the output schema.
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
//! let runtime = tokio::runtime::Builder::new_current_thread()
//!     .enable_time()
//!     .build()
//!     .unwrap();
//! let out = runtime.block_on(async move {
//!     let generation = isolate
//!         .load(stack, EffectTable::new(100), ResourceLimits::default())
//!         .await
//!         .unwrap();
//!     generation.invoke(&main, json!(41)).await.unwrap()
//! });
//! assert_eq!(out, json!(42));
//! ```
//!
//! # Resource limits (1.3)
//!
//! `memory_bytes` → `AsyncRuntime::set_memory_limit` (0 = unlimited,
//! per rquickjs), `wall_time` → both the runtime interrupt handler
//! (checked against a per-instance deadline, stopping synchronous
//! loops) and a `tokio::time::timeout` around the whole
//! load/invoke future (stopping await points, tripping the instance
//! cancel flag) (0 = no deadline), `max_effect_calls` → a per-invoke
//! host-ceiling counter in this crate *in addition to* the
//! `EffectTable`'s own (immutable) budget, which the caller normally
//! constructs from the same limit. On top of the host ceiling, each
//! layer's (and helper's) own budget from the composed stack is
//! enforced per invoke on that layer's own effect calls through a
//! per-layer counter: a low-budget declared sub-slot never throttles
//! unrelated slots, and a layer exhausting its own budget fails with
//! the standard `effect call budget exhausted (limit <N>)` error.
//! The JS stack size is capped via `set_max_stack_size`.
//!
//! # Generations (1.4) and the instance pool (A1)
//!
//! [`Isolate::load`] builds and evaluates the first instance in a
//! fresh runtime and context and returns a handle only on success;
//! on failure it returns `Error::LoadFailed` and yields no handle,
//! leaving any previously loaded generation untouched. A generation
//! holds a **pool** of instances (`Mutex<Vec<LoadedInstance>>` plus
//! the immutable spec to build more): an invoke pops an instance or
//! lazily spawns a fresh one from the same immutable
//! [`ModuleStack`] when every pooled instance is busy, and returns
//! the instance to the pool on success — instances that errored or
//! timed out are dropped instead. Because each instance is its own
//! QuickJS runtime, invocations on one generation run concurrently
//! and an effect handler may safely re-enter the same generation
//! (even the same `Runtime`, on a second slot) without deadlock.
//! [`Generation::inflight`] is tracked with an RAII guard: a
//! generation stays valid while calls run on it and is freed once
//! its last in-flight call finishes and every `Arc` handle is
//! dropped.
//!
//! Entry points may be synchronous or `async`; a promise result is
//! awaited by the host. Top-level `await` during module evaluation
//! is awaited at load (bounded by the wall-time timeout). Values
//! cross the boundary as JSON; JS `undefined` (including a missing
//! return value) converts to JSON `null`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use clay_core::{
    BoxFuture, CapabilityGrant, CapabilitySet, EffectTable, Error, Generation, GenerationId,
    Isolate, Language, LayerKind, ModuleId, ModuleStack, ResourceLimits, Result, SlotSchemaSet,
};
use rquickjs::context::intrinsic::{
    DOMException, Date, Eval, Json, MapSet, Promise, Proxy, RegExp, RegExpCompiler, TypedArrays,
    WeakRef,
};
use rquickjs::function::Async;
use rquickjs::loader::{ImportAttributes, Loader, Resolver};
use rquickjs::promise::MaybePromise;
use rquickjs::{
    AsyncContext, AsyncRuntime, CatchResultExt, CaughtError, Ctx, Error as JsError, Exception,
    FromJs, Function, Module, Object, Value,
};
use serde_json::Value as JsonValue;

/// Intrinsics installed in every instance context: the standard set
/// except `Performance`. `Eval` is included only because QuickJS
/// gates the host-side `JS_EvalInternal` (used by rquickjs module
/// declaration/evaluation) on it; the JS-visible `eval`/`Function`
/// globals (installed by the base objects) are deleted by
/// `neutralize_ambient_globals` before any guest code runs. Never
/// `AsyncContext::full`.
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

/// Bound on idle instances kept in a generation's pool; concurrent
/// invokes beyond this spawn-and-drop rather than pooling unboundedly.
const MAX_POOLED_INSTANCES: usize = 32;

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
/// module (per invoke) from its (snapshot) capability set.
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

    /// Resolve one layer's capability set for a load.
    ///
    /// Precedence: an explicit per-layer map keyed by layer VM name
    /// (the `Runtime` path, authoritative) → a per-module set
    /// configured on this isolate for the layer's guest id (head
    /// layers only: a configured set names the module an invoke
    /// enters, not every layer below it) → this layer's grants in the
    /// composed stack (slot ∩ overlay-declared, filtered to registered
    /// effects) when no default set is configured → the default set.
    fn resolve_layer_capabilities(
        &self,
        vm_name: &str,
        guest_id: &ModuleId,
        is_head: bool,
        layer_grants: &[CapabilityGrant],
        effects: &EffectTable,
        override_capabilities: Option<&BTreeMap<String, CapabilitySet>>,
    ) -> CapabilitySet {
        if let Some(map) = override_capabilities {
            return map.get(vm_name).cloned().unwrap_or_default();
        }
        if is_head && self.module_capabilities.contains_key(guest_id) {
            return self.capabilities_for(guest_id).clone();
        }
        if self.default_capabilities.is_empty() {
            return CapabilitySet::from_registered_grants(layer_grants, effects);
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

/// Shared wall-time state of one instance: the deadline consulted by
/// the runtime interrupt handler (stops synchronous JS loops), the
/// tripped flag the handler sets, and the cancel flag set when a
/// `tokio::time::timeout` fires at an await point (the handler then
/// interrupts any JS that resumes afterwards; the instance itself is
/// discarded by the caller on timeout).
struct DeadlineState {
    deadline: Mutex<Option<Instant>>,
    tripped: AtomicBool,
    cancel: Arc<AtomicBool>,
}

impl DeadlineState {
    fn new() -> Self {
        Self {
            deadline: Mutex::new(None),
            tripped: AtomicBool::new(false),
            cancel: Arc::new(AtomicBool::new(false)),
        }
    }

    fn arm(&self, wall_time: Duration) {
        self.tripped.store(false, Ordering::SeqCst);
        self.cancel.store(false, Ordering::SeqCst);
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

    fn interrupted(&self) -> bool {
        self.cancel.load(Ordering::SeqCst) || self.expired()
    }

    fn trip_cancel(&self) {
        self.tripped.store(true, Ordering::SeqCst);
        self.cancel.store(true, Ordering::SeqCst);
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

/// The guest module-specifier rules (1.1). A specifier is accepted
/// only if it names a module in the composed stack, either exactly by
/// guest module id (`"helper"`, `"observation/json-ld"`) or relative
/// (`"./helper"` resolved against the importing module's guest-id
/// directory). Everything else is rejected with a reason: any scheme
/// (`node:`, `file:`, `http(s):`, `data:`, internal VM names, …),
/// absolute paths, backslashes, `..` segments, `.ts`-family
/// extensions, query/fragment suffixes, empty segments, and any bare
/// or relative name that is not a stack module (`"fs"`, `"./missing"`).
/// The exact specifier `clay:prev` never reaches this function: the
/// resolver handles it per importing layer first (see
/// [`resolve_import`]).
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
            "schemes are not allowed (no node:, file:, http(s):, data: or internal layer names)",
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

/// VM name of the host-only prev-effects registry module. Guest code
/// cannot import it (the `:` scheme is rejected for guest importers);
/// the synthetic `clay:prev` wrappers import it, and the host writes
/// each invoke's per-layer effects objects into it.
const PREV_REGISTRY_VM: &str = "clay:prev-registry";

/// Source of the prev-effects registry: a module-scope map from
/// wrapper VM name to the previous layer's frozen effects object for
/// the current invoke. Only wrappers (and the host, via the module
/// namespace) can reach the setter/getter — wrappers do not re-export
/// them, so guest code importing `clay:prev` cannot tamper.
const PREV_REGISTRY_SOURCE: &str = "\
const effectsByWrapper = new Map();\
export function setPrevEffects(key, effects) { effectsByWrapper.set(key, effects); }\
export function getPrevEffects(key) {\
  const effects = effectsByWrapper.get(key);\
  if (effects === undefined) { throw new Error(\"clay:prev effects are not bound for this invocation\"); }\
  return effects;\
}\
export function clearPrevEffects(key) { effectsByWrapper.delete(key); }\
const effectsByLayer = new Map();\
export function setLayerEffects(vm, effects) { effectsByLayer.set(vm, effects); }\
export function getLayerEffects(vm) {\
  const effects = effectsByLayer.get(vm);\
  if (effects === undefined) { throw new Error(\"clay:slot effects are not bound for this invocation\"); }\
  return effects;\
}\
export function clearLayerEffects(vm) { effectsByLayer.delete(vm); }\
const slotValidatorsByWrapper = new Map();\
export function setSlotValidators(key, validateInput, validateOutput) {\
  slotValidatorsByWrapper.set(key, { validateInput, validateOutput });\
}\
export function getSlotInputValidator(key) {\
  const pair = slotValidatorsByWrapper.get(key);\
  if (pair === undefined) { throw new Error(\"clay:slot validators are not bound for this invocation\"); }\
  return pair.validateInput;\
}\
export function getSlotOutputValidator(key) {\
  const pair = slotValidatorsByWrapper.get(key);\
  if (pair === undefined) { throw new Error(\"clay:slot validators are not bound for this invocation\"); }\
  return pair.validateOutput;\
}\
export function clearSlotValidators(key) { slotValidatorsByWrapper.delete(key); }\
";

/// VM name of the synthetic `clay:prev` wrapper for one extends layer.
fn prev_wrapper_vm(
    overlay: &clay_core::OverlayName,
    version: &clay_core::Version,
    slot: &ModuleId,
) -> String {
    format!("clay:prev-for/{overlay}@{version}/{slot}")
}

/// Source of the synthetic wrapper bound for one extends layer: the
/// guest-visible 1-argument `prev(input)` that calls the previous
/// layer's default export with that layer's own effects object.
fn prev_wrapper_source(prev_vm: &str, wrapper_vm: &str) -> String {
    format!(
        "import prevRaw from \"{prev_vm}\";\n\
         import {{ getPrevEffects }} from \"{PREV_REGISTRY_VM}\";\n\
         export default async function prev(input) {{\
             return prevRaw(input, getPrevEffects(\"{wrapper_vm}\"));\
         }}\n"
    )
}

/// VM name of the synthetic `clay:slot/<slot>` wrapper for one slot:
/// an async 1-argument function bound to the slot's head layer. One
/// wrapper per slot per generation (the head VM is fixed for a
/// composed stack), keyed separately from every other slot's wrapper
/// and effects so nested/concurrent cross-slot calls never mix.
fn slot_wrapper_vm(slot: &ModuleId) -> String {
    format!("clay:slot-for/{slot}")
}

/// Source of the synthetic `clay:slot/<slot>` wrapper: validates the
/// input with the host-bound Rust validator for this wrapper, calls
/// the head layer with the head's own effects (fetched by head VM
/// name from the registry), and validates the result. The head is
/// imported as a namespace, not by default binding, so a slot whose
/// module has no default export still loads (such slots are legal
/// named-export library modules); calling its `clay:slot` wrapper
/// fails at call time instead.
fn slot_wrapper_source(head_vm: &str, wrapper_vm: &str, slot: &str) -> String {
    format!(
        "import * as targetNs from \"{head_vm}\";\n\
         import {{ getLayerEffects, getSlotInputValidator, getSlotOutputValidator }} \
from \"{PREV_REGISTRY_VM}\";\n\
         export default async function slotCall(input) {{\
             const checked = await getSlotInputValidator(\"{wrapper_vm}\")(input);\
             const targetRaw = targetNs.default;\
             if (typeof targetRaw !== \"function\") {{\
                 throw new Error(\"clay:slot '{slot}' target layer has no default export function\");\
             }}\
             const result = await targetRaw(checked, getLayerEffects(\"{head_vm}\"));\
             return await getSlotOutputValidator(\"{wrapper_vm}\")(result);\
         }}\n"
    )
}

/// How the module declared under an internal VM name may resolve its
/// imports.
#[derive(Clone, Debug, PartialEq, Eq)]
enum ImportContext {
    /// A slot-chain layer. `wrapper_vm` is set only for extends
    /// layers — the sole modules allowed to import `clay:prev`.
    Slot {
        guest_id: String,
        owner_key: String,
        wrapper_vm: Option<String>,
    },
    /// An overlay helper module (never may import `clay:prev`).
    Helper { guest_id: String, owner_key: String },
    /// A host-generated `clay:prev` or `clay:slot/<slot>` wrapper: may
    /// import only internal VM names declared by the host (prev/head
    /// layer, registry).
    Wrapper,
    /// The host-only prev-effects registry (imports nothing).
    Registry,
}

/// Everything [`resolve_import`] needs, built once per generation
/// from the composed stack. All names are internal VM names except
/// the guest-id maps.
#[derive(Clone, Debug, Default)]
struct ResolverData {
    contexts: HashMap<String, ImportContext>,
    /// Flat guest ids (slots + every helper id) for specifier checks.
    guest_ids: HashSet<String>,
    /// Guest id → head layer VM name (slot heads; last helper wins).
    head_vm_by_guest: HashMap<String, String>,
    /// (owner key, guest id) → helper VM name shipped by that owner.
    helper_vm_by_owner: HashMap<(String, String), String>,
    /// Guest slot id → its `clay:slot/<slot>` wrapper VM name. Only
    /// true slots (base or declared) appear here; helper ids do not.
    slot_wrapper_by_guest: HashMap<String, String>,
    /// Guest slot id → its reachable grants: the union of effective
    /// `(effect, constraint)` grants across **all** layers in the
    /// slot's chain (base/declared, replaces, every extends). The
    /// `clay:slot/<slot>` subset check (I2) requires an importer to
    /// hold every reachable grant, because any layer in the chain is
    /// reachable at call time (an extends head via `clay:prev`).
    slot_reachable_grants: HashMap<String, Vec<CapabilityGrant>>,
    /// Importing layer/helper VM name → that layer's own effective
    /// grants (slot layer or helper grants from the composed stack).
    importer_grants_by_vm: HashMap<String, Vec<CapabilityGrant>>,
    /// Every declared internal VM name.
    all_vms: HashSet<String>,
}

/// Resolve one import: `base` is the importing module's internal VM
/// name, `name` the guest specifier as written. Returns the internal
/// VM name to load, or a rejection reason.
fn resolve_import(
    base: &str,
    name: &str,
    data: &ResolverData,
) -> std::result::Result<String, String> {
    // Host-initiated imports (`Module::import` from Rust, for the
    // entry layer and the prev registry) arrive with an empty base;
    // guest imports always carry their module's VM name as base.
    if base.is_empty() {
        if data.all_vms.contains(name) {
            return Ok(name.to_string());
        }
        return Err(format!(
            "module specifier '{name}' rejected: not a host-declared layer"
        ));
    }
    let Some(context) = data.contexts.get(base) else {
        return Err(format!(
            "module specifier '{name}' rejected: importing module '{base}' is not in the composed stack"
        ));
    };
    if matches!(context, ImportContext::Wrapper) {
        if data.all_vms.contains(name) {
            return Ok(name.to_string());
        }
        return Err(format!(
            "module specifier '{name}' rejected: wrapper modules may only import host-declared layers"
        ));
    }
    if name == "clay:prev" {
        return match context {
            ImportContext::Slot {
                wrapper_vm: Some(wrapper_vm),
                ..
            } => Ok(wrapper_vm.clone()),
            _ => Err(
                "module specifier 'clay:prev' rejected: invalid 'clay:prev' import — \
                 only an extends layer's slot module may import 'clay:prev' \
                 (InvalidPrevImport)"
                    .to_string(),
            ),
        };
    }
    if let Some(rest) = name.strip_prefix("clay:slot/") {
        // Cross-slot calls (A3): any slot or helper layer may import a
        // slot that exists in the composed stack; the wrapper runs the
        // target head with the head's own effects (see module docs).
        if !matches!(
            context,
            ImportContext::Slot { .. } | ImportContext::Helper { .. }
        ) {
            return Err(format!(
                "module specifier '{name}' rejected: 'clay:slot/<slot_id>' may only \
                 be imported by slot or helper modules"
            ));
        }
        if rest.is_empty()
            || rest.contains('?')
            || rest.contains('#')
            || rest.contains('\\')
            || rest.contains(':')
            || rest
                .split('/')
                .any(|segment| segment.is_empty() || segment == "." || segment == "..")
        {
            return Err(format!(
                "module specifier '{name}' rejected: invalid 'clay:slot/<slot_id>' target"
            ));
        }
        return match data.slot_wrapper_by_guest.get(rest) {
            Some(wrapper_vm) => {
                // Capability-subset attenuation (I2): visibility of a
                // slot does not grant authority to exercise effects
                // its chain can reach. Every reachable grant of the
                // target (union across all layers in its chain) must
                // be held exact-match by the importing layer/helper.
                // `clay:prev` is not checked here — it binds the
                // previous layer under that layer's own grants.
                let reachable = data
                    .slot_reachable_grants
                    .get(rest)
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                let importer_grants = data
                    .importer_grants_by_vm
                    .get(base)
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                if let Some(missing) = reachable
                    .iter()
                    .find(|grant| !importer_grants.contains(grant))
                {
                    return Err(format!(
                        "module specifier '{name}' rejected: capability escalation — \
                         target slot '{rest}' can exercise effect '{}' which is not \
                         granted to importing layer '{base}' (exact-match required)",
                        missing.effect
                    ));
                }
                Ok(wrapper_vm.clone())
            }
            None => Err(format!(
                "module specifier '{name}' rejected: slot '{rest}' does not exist in \
                 the composed stack (invalid 'clay:slot/<slot_id>' import)"
            )),
        };
    }

    let (guest_id, owner_key) = match context {
        ImportContext::Slot {
            guest_id,
            owner_key,
            ..
        }
        | ImportContext::Helper {
            guest_id,
            owner_key,
        } => (guest_id, owner_key),
        ImportContext::Wrapper | ImportContext::Registry => {
            unreachable!("handled above")
        }
    };
    let candidate = resolve_specifier(guest_id, name, &data.guest_ids)?;
    // Self-import of the serving slot resolves to this very layer.
    if candidate == *guest_id && matches!(context, ImportContext::Slot { .. }) {
        return Ok(base.to_string());
    }
    // A helper shipped by the same overlay layer shadows the flat view.
    if let Some(vm) = data
        .helper_vm_by_owner
        .get(&(owner_key.clone(), candidate.clone()))
    {
        return Ok(vm.clone());
    }
    match data.head_vm_by_guest.get(&candidate) {
        Some(vm) => Ok(vm.clone()),
        None => Err(format!(
            "module specifier '{name}' rejected: '{candidate}' has no serving layer in the composed stack"
        )),
    }
}

/// Resolver serving composed-stack layers by internal VM name (see
/// [`resolve_import`]).
struct StackResolver {
    data: Arc<ResolverData>,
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
        match resolve_import(base, name, &self.data) {
            Ok(resolved) => Ok(resolved),
            Err(reason) => Err(JsError::new_resolving_message(base, name, reason)),
        }
    }
}

/// Loader serving module sources from the composed stack only,
/// keyed by internal VM name. Defense in depth behind the resolver:
/// an unknown name is a load error, never a host filesystem read.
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

/// Message for a caught JS failure (promise rejection / job error),
/// unwrapping the exception value.
fn caught_message<'js>(ctx: &Ctx<'js>, error: CaughtError<'js>) -> String {
    match error {
        CaughtError::Exception(exception) => exception
            .message()
            .filter(|m| !m.is_empty())
            .unwrap_or_else(|| "JS exception".to_string()),
        CaughtError::Value(value) => value_message(ctx, &value),
        CaughtError::Error(error) => error_message(ctx, &error),
    }
}

/// Resolve a queued-job failure token to its JS exception message
/// using a context from the same runtime.
async fn job_error_message(context: &AsyncContext, error: rquickjs::JobError) -> String {
    context
        .with(|ctx| match error.into_value(&ctx) {
            Ok(value) => value_message(&ctx, &value),
            Err(err) => error_message(&ctx, &err),
        })
        .await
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

/// Create the async JS function backing one `effects.<name>`
/// property. Calling it returns a JS promise that resolves with the
/// handler's JSON result (or rejects with the clay-core error as an
/// `Error`), so guest code can `await` it or compose it with
/// `Promise.all`. A named helper (rather than an inline closure) so
/// the closure's `Ctx`/`Value` lifetimes unify on `'js`.
#[allow(clippy::too_many_arguments)]
fn make_effect_function<'js>(
    ctx: &Ctx<'js>,
    caller: CapabilitySet,
    table: EffectTable,
    effect_name: clay_core::EffectName,
    constraint: JsonValue,
    call_counter: Arc<AtomicUsize>,
    max_effect_calls: usize,
    layer_call_counter: Arc<AtomicUsize>,
    layer_budget: usize,
) -> std::result::Result<Function<'js>, String> {
    let function_name = effect_name.as_str().to_string();
    let function = Function::new(
        ctx.clone(),
        Async(move |ctx: Ctx<'js>, input: Value<'js>| {
            let caller = caller.clone();
            let table = table.clone();
            let effect_name = effect_name.clone();
            let constraint = constraint.clone();
            let call_counter = Arc::clone(&call_counter);
            let layer_call_counter = Arc::clone(&layer_call_counter);
            async move {
                let throw =
                    |ctx: &Ctx<'js>, message: &str| Err(Exception::throw_message(ctx, message));
                let input_json = match js_to_json(&ctx, &input) {
                    Ok(value) => value,
                    Err(message) => return throw(&ctx, &message),
                };
                // Per-layer budget first: this layer's own calls are
                // capped by its own budget from the composed stack.
                // Then the isolate-level per-invoke host ceiling
                // (1.3), on top of the EffectTable's own budget
                // enforced inside `call`. The layer claim is rolled
                // back if the host ceiling rejects, so a caught
                // denial does not silently spend layer budget.
                if layer_call_counter.fetch_add(1, Ordering::SeqCst) >= layer_budget {
                    return throw(
                        &ctx,
                        &format!("effect call budget exhausted (limit {layer_budget})"),
                    );
                }
                if call_counter.fetch_add(1, Ordering::SeqCst) >= max_effect_calls {
                    layer_call_counter.fetch_sub(1, Ordering::SeqCst);
                    return throw(
                        &ctx,
                        &format!("effect call budget exhausted (limit {max_effect_calls})"),
                    );
                }
                match table
                    .call(&caller, &effect_name, &constraint, input_json)
                    .await
                {
                    Ok(output) => match json_to_js(&ctx, &output) {
                        Ok(value) => Ok(value),
                        Err(message) => throw(&ctx, &message),
                    },
                    Err(error) => throw(&ctx, &error.to_string()),
                }
            }
        }),
    )
    .map_err(|error| error_message(ctx, &error))?;
    function
        .set_name(function_name.as_str())
        .map_err(|error| error_message(ctx, &error))?;
    Ok(function)
}

/// Create the host-bound Rust validator backing one side of a
/// `clay:slot/<slot>` wrapper: converts the JS value to JSON,
/// validates it against the slot's compiled input (or output)
/// schema, and returns the JSON-equivalent JS value. A schema
/// mismatch throws an `Error` carrying the clay-core schema message,
/// which the wrapper propagates to the caller at its `await`.
fn make_slot_validator_function<'js>(
    ctx: &Ctx<'js>,
    schemas: Arc<SlotSchemaSet>,
    slot: ModuleId,
    validate_input: bool,
) -> std::result::Result<Function<'js>, String> {
    let function_name = if validate_input {
        "validateSlotInput"
    } else {
        "validateSlotOutput"
    };
    let function = Function::new(
        ctx.clone(),
        Async(move |ctx: Ctx<'js>, input: Value<'js>| {
            let schemas = Arc::clone(&schemas);
            let slot = slot.clone();
            async move {
                let throw =
                    |ctx: &Ctx<'js>, message: &str| Err(Exception::throw_message(ctx, message));
                let input_json = match js_to_json(&ctx, &input) {
                    Ok(value) => value,
                    Err(message) => return throw(&ctx, &message),
                };
                let outcome = if validate_input {
                    schemas.validate_input(&slot, &input_json)
                } else {
                    schemas.validate_output(&slot, &input_json)
                };
                match outcome {
                    Ok(()) => match json_to_js(&ctx, &input_json) {
                        Ok(value) => Ok(value),
                        Err(message) => throw(&ctx, &message),
                    },
                    Err(error) => throw(&ctx, &error.to_string()),
                }
            }
        }),
    )
    .map_err(|error| error_message(ctx, &error))?;
    function
        .set_name(function_name)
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
    layer_call_counter: &Arc<AtomicUsize>,
    layer_budget: usize,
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
            Arc::clone(layer_call_counter),
            layer_budget,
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

/// Immutable per-generation spec for building instances: the ordered
/// module list (internal VM name, source; declaration/evaluation
/// order), the loader sources keyed by VM name, the resolver data,
/// and the resource limits.
#[derive(Clone)]
struct InstanceSpec {
    modules: Arc<Vec<(String, String)>>,
    sources: Arc<BTreeMap<String, String>>,
    resolver_data: Arc<ResolverData>,
    limits: ResourceLimits,
}

/// One QuickJS instance: its own `AsyncRuntime` + `AsyncContext`
/// (modules already declared and evaluated), its own deadline/cancel
/// state and its own per-invoke effect-call counter. Instances are
/// never shared between concurrent invokes.
struct LoadedInstance {
    context: AsyncContext,
    deadline: Arc<DeadlineState>,
    cancel: Arc<AtomicBool>,
    call_counter: Arc<AtomicUsize>,
}

/// Build (and fully evaluate) one fresh instance from `spec`.
/// Errors are human-readable messages; wall-time failures are
/// prefixed so callers can distinguish them by substring.
async fn build_instance(spec: &InstanceSpec) -> std::result::Result<LoadedInstance, String> {
    let runtime = AsyncRuntime::new()
        .map_err(|error| format!("failed to create QuickJS runtime: {error}"))?;
    runtime
        .set_memory_limit(usize::try_from(spec.limits.memory_bytes).unwrap_or(usize::MAX))
        .await;
    runtime.set_max_stack_size(MAX_STACK_SIZE).await;
    runtime
        .set_loader(
            StackResolver {
                data: Arc::clone(&spec.resolver_data),
            },
            StackLoader {
                sources: Arc::clone(&spec.sources),
            },
        )
        .await;

    let deadline = Arc::new(DeadlineState::new());
    {
        let handler_state = Arc::clone(&deadline);
        runtime
            .set_interrupt_handler(Some(Box::new(move || {
                if handler_state.interrupted() {
                    handler_state.tripped.store(true, Ordering::SeqCst);
                    true
                } else {
                    false
                }
            })))
            .await;
    }
    let cancel = Arc::clone(&deadline.cancel);
    let call_counter = Arc::new(AtomicUsize::new(0));

    deadline.arm(spec.limits.wall_time);
    let context = AsyncContext::custom::<Intrinsics>(&runtime)
        .await
        .map_err(|error| format!("failed to create QuickJS context: {error}"))?;

    let modules = Arc::clone(&spec.modules);
    let evaluate = async {
        context
            .async_with(async move |ctx| {
                neutralize_ambient_globals(&ctx);

                // Declare (compile) every module first, then evaluate
                // each one: a syntax error anywhere fails the load
                // before any module's top-level code has run.
                let mut declared = Vec::with_capacity(modules.len());
                for (vm_name, source) in modules.iter() {
                    let module = Module::declare(ctx.clone(), vm_name.as_str(), source.clone())
                        .map_err(|error| {
                            format!("module '{vm_name}': {}", error_message(&ctx, &error))
                        })?;
                    declared.push((vm_name.clone(), module));
                }

                for (vm_name, module) in declared {
                    let (_evaluated, promise) = module.eval().map_err(|error| {
                        format!("module '{vm_name}': {}", error_message(&ctx, &error))
                    })?;
                    promise
                        .into_future::<Value<'_>>()
                        .await
                        .catch(&ctx)
                        .map_err(|error| {
                            format!("module '{vm_name}': {}", caught_message(&ctx, error))
                        })?;
                }
                Ok::<(), String>(())
            })
            .await
    };

    let outcome = if spec.limits.wall_time.is_zero() {
        evaluate.await
    } else {
        match tokio::time::timeout(spec.limits.wall_time, evaluate).await {
            Ok(outcome) => outcome,
            Err(_elapsed) => {
                deadline.trip_cancel();
                return Err(format!(
                    "wall-time limit ({:?}) exceeded while evaluating the stack",
                    spec.limits.wall_time
                ));
            }
        }
    };

    let tripped = deadline.tripped();
    match outcome {
        Ok(Ok(())) => {
            deadline.clear();
            Ok(LoadedInstance {
                context,
                deadline,
                cancel,
                call_counter,
            })
        }
        Ok(Err(message)) if tripped => Err(format!(
            "wall-time limit ({:?}) exceeded while evaluating the stack: {message}",
            spec.limits.wall_time
        )),
        Ok(Err(message)) => Err(message),
        Err(job_error) => {
            let message = job_error_message(&context, job_error).await;
            deadline.clear();
            if tripped {
                Err(format!(
                    "wall-time limit ({:?}) exceeded while evaluating the stack: {message}",
                    spec.limits.wall_time
                ))
            } else {
                Err(format!("guest job threw: {message}"))
            }
        }
    }
}

/// One `clay:slot/<slot>` wrapper binding: the wrapper VM, the target
/// slot, and the slot head's layer VM name (the key its effects object
/// is bound under per invoke, so the caller's effects never leak in).
#[derive(Clone, Debug)]
struct SlotBinding {
    wrapper_vm: String,
    slot: ModuleId,
    head_vm: String,
}

struct QuickJsGeneration {
    id: GenerationId,
    /// Guest entry id → head layer VM name.
    entries: Arc<HashMap<ModuleId, String>>,
    /// Layer VM name → capability set (every slot layer and helper).
    capabilities: Arc<HashMap<String, CapabilitySet>>,
    /// Layer VM name → that layer's own effect-call budget (every
    /// slot layer and helper, from the composed stack).
    layer_budgets: Arc<HashMap<String, usize>>,
    /// (wrapper VM name, previous layer VM name) per extends layer:
    /// at invoke, the previous layer's effects object is bound under
    /// the wrapper's key in the prev-effects registry.
    prev_bindings: Arc<Vec<(String, String)>>,
    /// Per-slot `clay:slot/<slot>` wrapper bindings (A3).
    slot_bindings: Arc<Vec<SlotBinding>>,
    /// Compiled slot schemas for cross-slot validation (A3).
    schemas: Arc<SlotSchemaSet>,
    effects_table: EffectTable,
    limits: ResourceLimits,
    spec: InstanceSpec,
    pool: Mutex<Vec<LoadedInstance>>,
    inflight: AtomicUsize,
}

struct InflightGuard<'a>(&'a AtomicUsize);

impl Drop for InflightGuard<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl QuickJsGeneration {
    fn lock_pool(&self) -> MutexGuard<'_, Vec<LoadedInstance>> {
        self.pool
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Pop an idle instance, or build a fresh one when all pooled
    /// instances are busy (concurrent / re-entrant invokes). The pool
    /// lock is never held across an `.await`.
    async fn acquire_instance(&self) -> std::result::Result<LoadedInstance, String> {
        {
            let mut pool = self.lock_pool();
            if let Some(instance) = pool.pop() {
                return Ok(instance);
            }
        }
        build_instance(&self.spec).await
    }

    fn return_instance(&self, instance: LoadedInstance) {
        let mut pool = self.lock_pool();
        if pool.len() < MAX_POOLED_INSTANCES {
            pool.push(instance);
        }
    }

    async fn invoke_async(&self, entry: &ModuleId, input: JsonValue) -> Result<JsonValue> {
        // Guest entry id → head layer VM name (slots) or last helper.
        let Some(entry_vm) = self.entries.get(entry).cloned() else {
            return Err(Error::ModuleNotFound(entry.clone()));
        };
        self.inflight.fetch_add(1, Ordering::SeqCst);
        let _guard = InflightGuard(&self.inflight);

        let instance = match self.acquire_instance().await {
            Ok(instance) => instance,
            Err(message) => return Err(Error::InvokeFailed(message)),
        };
        instance.call_counter.store(0, Ordering::SeqCst);
        instance.deadline.arm(self.limits.wall_time);

        let entry_name = entry.to_string();
        let capabilities = Arc::clone(&self.capabilities);
        let layer_budgets = Arc::clone(&self.layer_budgets);
        let prev_bindings = Arc::clone(&self.prev_bindings);
        let slot_bindings = Arc::clone(&self.slot_bindings);
        let schemas = Arc::clone(&self.schemas);
        let effects_table = self.effects_table.clone();
        let call_counter = Arc::clone(&instance.call_counter);
        let max_effect_calls = self.limits.max_effect_calls;

        let run = async {
            instance
                .context
                .async_with(async move |ctx| {
                    // Build this invoke's frozen effects objects for the
                    // entry layer, for every layer that is some extends
                    // layer's `prev` target, and for every slot head a
                    // `clay:slot/<slot>` wrapper may call — each from its
                    // own capability set, all sharing this instance's
                    // per-invoke host-ceiling counter, and each with its
                    // own fresh per-layer counter capped by that layer's
                    // budget from the composed stack. Keyed by layer VM
                    // name, so a cross-slot call always fetches the
                    // *target head's* effects, never a caller's, and
                    // nested / concurrent (`Promise.all`) calls cannot
                    // mix them.
                    let mut effects_by_vm: BTreeMap<String, Object<'_>> = BTreeMap::new();
                    let mut needed: Vec<&str> = vec![entry_vm.as_str()];
                    for (_wrapper_vm, prev_vm) in prev_bindings.iter() {
                        needed.push(prev_vm.as_str());
                    }
                    for binding in slot_bindings.iter() {
                        needed.push(binding.head_vm.as_str());
                    }
                    for vm in needed {
                        if effects_by_vm.contains_key(vm) {
                            continue;
                        }
                        let caps = capabilities
                            .get(vm)
                            .expect("capabilities snapshotted for every stack layer");
                        let layer_budget = layer_budgets
                            .get(vm)
                            .copied()
                            .expect("budgets snapshotted for every stack layer");
                        let layer_counter = Arc::new(AtomicUsize::new(0));
                        let effects = build_effects(
                            &ctx,
                            caps,
                            &effects_table,
                            &call_counter,
                            max_effect_calls,
                            &layer_counter,
                            layer_budget,
                        )?;
                        effects_by_vm.insert(vm.to_string(), effects);
                    }

                    // Bind each extends layer's `prev` wrapper to the
                    // previous layer's effects object for this invoke,
                    // via the host-only registry (guest code cannot
                    // import it or the setter).
                    if !prev_bindings.is_empty() {
                        let registry: Object<'_> = match Module::import(&ctx, PREV_REGISTRY_VM) {
                            Ok(promise) => promise
                                .into_future()
                                .await
                                .catch(&ctx)
                                .map_err(|error| caught_message(&ctx, error))?,
                            Err(error) => return Err(error_message(&ctx, &error)),
                        };
                        let set_prev: Function<'_> = registry
                            .get("setPrevEffects")
                            .map_err(|error| error_message(&ctx, &error))?;
                        for (wrapper_vm, prev_vm) in prev_bindings.iter() {
                            let prev_effects = effects_by_vm
                                .get(prev_vm)
                                .expect("prev layer effects built above");
                            set_prev
                                .call::<_, Value<'_>>((wrapper_vm.as_str(), prev_effects.clone()))
                                .map_err(|error| error_message(&ctx, &error))?;
                        }
                    }

                    // Bind each `clay:slot/<slot>` wrapper for this
                    // invoke: the target head's own effects object
                    // (keyed by head VM name) and Rust input/output
                    // validators compiled from the slot's schemas
                    // (keyed by wrapper VM name), via the host-only
                    // registry. No binding is ever shared across
                    // layers, so the caller's authority cannot leak
                    // into the callee (and vice versa).
                    if !slot_bindings.is_empty() {
                        let registry: Object<'_> = match Module::import(&ctx, PREV_REGISTRY_VM) {
                            Ok(promise) => promise
                                .into_future()
                                .await
                                .catch(&ctx)
                                .map_err(|error| caught_message(&ctx, error))?,
                            Err(error) => return Err(error_message(&ctx, &error)),
                        };
                        let set_layer_effects: Function<'_> = registry
                            .get("setLayerEffects")
                            .map_err(|error| error_message(&ctx, &error))?;
                        let set_slot_validators: Function<'_> = registry
                            .get("setSlotValidators")
                            .map_err(|error| error_message(&ctx, &error))?;
                        for binding in slot_bindings.iter() {
                            let head_effects = effects_by_vm
                                .get(binding.head_vm.as_str())
                                .expect("slot head effects built above");
                            set_layer_effects
                                .call::<_, Value<'_>>((
                                    binding.head_vm.as_str(),
                                    head_effects.clone(),
                                ))
                                .map_err(|error| error_message(&ctx, &error))?;
                            let validate_input = make_slot_validator_function(
                                &ctx,
                                Arc::clone(&schemas),
                                binding.slot.clone(),
                                true,
                            )?;
                            let validate_output = make_slot_validator_function(
                                &ctx,
                                Arc::clone(&schemas),
                                binding.slot.clone(),
                                false,
                            )?;
                            set_slot_validators
                                .call::<_, Value<'_>>((
                                    binding.wrapper_vm.as_str(),
                                    validate_input,
                                    validate_output,
                                ))
                                .map_err(|error| error_message(&ctx, &error))?;
                        }
                    }

                    let namespace: Object<'_> = match Module::import(&ctx, entry_vm.as_str()) {
                        Ok(promise) => promise
                            .into_future()
                            .await
                            .catch(&ctx)
                            .map_err(|error| caught_message(&ctx, error))?,
                        Err(error) => return Err(error_message(&ctx, &error)),
                    };
                    let default: Value<'_> = namespace
                        .get("default")
                        .map_err(|error| error_message(&ctx, &error))?;
                    if default.is_undefined() {
                        return Err(format!(
                            "module '{entry_name}' has no default export (entry point is `export default function main(input, effects)`)")
                        );
                    }
                    let main_function =
                        Function::from_js(&ctx, default).map_err(|_| {
                            format!("default export of module '{entry_name}' is not a function")
                        })?;
                    let effects = effects_by_vm
                        .get(entry_vm.as_str())
                        .expect("entry layer effects built above")
                        .clone();
                    let input_js = json_to_js(&ctx, &input)?;
                    let output: Value<'_> = main_function
                        .call((input_js, effects))
                        .map_err(|error| error_message(&ctx, &error))?;
                    // Synchronous entries return a plain value; async
                    // entries (and sync entries returning an async
                    // effect call) return a promise: await either.
                    let resolved: Value<'_> =
                        MaybePromise::from_value(output).into_future().await.catch(&ctx).map_err(
                            |error| caught_message(&ctx, error),
                        )?;

                    // Unbind prev and `clay:slot` bindings before this
                    // instance returns to the pool: no effects object
                    // or validator outlives its invoke.
                    if !prev_bindings.is_empty() || !slot_bindings.is_empty() {
                        if let Ok(promise) = Module::import(&ctx, PREV_REGISTRY_VM) {
                            if let Ok(registry) =
                                promise.into_future::<Object<'_>>().await.catch(&ctx)
                            {
                                if let Ok(clear_prev) =
                                    registry.get::<_, Function<'_>>("clearPrevEffects")
                                {
                                    for (wrapper_vm, _prev_vm) in prev_bindings.iter() {
                                        let _ = clear_prev.call::<_, Value<'_>>((
                                            wrapper_vm.as_str(),
                                        ));
                                    }
                                }
                                if let Ok(clear_layer) =
                                    registry.get::<_, Function<'_>>("clearLayerEffects")
                                {
                                    for binding in slot_bindings.iter() {
                                        let _ = clear_layer.call::<_, Value<'_>>((
                                            binding.head_vm.as_str(),
                                        ));
                                    }
                                }
                                if let Ok(clear_validators) =
                                    registry.get::<_, Function<'_>>("clearSlotValidators")
                                {
                                    for binding in slot_bindings.iter() {
                                        let _ = clear_validators.call::<_, Value<'_>>((
                                            binding.wrapper_vm.as_str(),
                                        ));
                                    }
                                }
                            }
                        }
                    }

                    js_to_json(&ctx, &resolved)
                })
                .await
        };

        let outcome = if self.limits.wall_time.is_zero() {
            run.await
        } else {
            match tokio::time::timeout(self.limits.wall_time, run).await {
                Ok(outcome) => outcome,
                Err(_elapsed) => {
                    // Await point exceeded the wall time: trip the
                    // cancel flag (any resumed JS is interrupted) and
                    // discard the instance rather than pooling it.
                    instance.deadline.trip_cancel();
                    instance.cancel.store(true, Ordering::SeqCst);
                    return Err(Error::InvokeFailed(format!(
                        "wall-time limit ({:?}) exceeded during invoke of '{entry}'",
                        self.limits.wall_time
                    )));
                }
            }
        };

        let tripped = instance.deadline.tripped();
        instance.deadline.clear();

        match outcome {
            Ok(Ok(value)) => {
                if !tripped && !instance.cancel.load(Ordering::SeqCst) {
                    self.return_instance(instance);
                }
                Ok(value)
            }
            Ok(Err(message)) => {
                let message = if tripped {
                    format!(
                        "wall-time limit ({:?}) exceeded during invoke of '{entry}': {message}",
                        self.limits.wall_time
                    )
                } else {
                    message
                };
                Err(Error::InvokeFailed(message))
            }
            Err(job_error) => {
                let message = job_error_message(&instance.context, job_error).await;
                let message = if tripped {
                    format!(
                        "wall-time limit ({:?}) exceeded during invoke of '{entry}': {message}",
                        self.limits.wall_time
                    )
                } else {
                    format!("guest job threw: {message}")
                };
                Err(Error::InvokeFailed(message))
            }
        }
    }
}

impl Generation for QuickJsGeneration {
    fn id(&self) -> GenerationId {
        self.id
    }

    fn invoke(&self, entry: &ModuleId, input: JsonValue) -> BoxFuture<'_, Result<JsonValue>> {
        // Clone the entry id so the future borrows only `&self`.
        let entry = entry.clone();
        Box::pin(async move { self.invoke_async(&entry, input).await })
    }

    fn inflight(&self) -> usize {
        self.inflight.load(Ordering::SeqCst)
    }
}

impl QuickJsIsolate {
    async fn load_inner(
        &self,
        stack: Arc<ModuleStack>,
        effects: EffectTable,
        limits: ResourceLimits,
        override_capabilities: Option<&BTreeMap<String, CapabilitySet>>,
    ) -> Result<Arc<dyn Generation>> {
        // Compile every slot's schemas up front (base and declared):
        // `clay:slot/<slot>` wrappers validate through these, and a
        // malformed/external-$ref schema fails the load.
        let schemas = Arc::new(
            SlotSchemaSet::for_stack(&stack)
                .map_err(|error| Error::LoadFailed(error.to_string()))?,
        );
        // Declare every layer under its unique internal VM name, plus
        // the synthetic `clay:prev` wrappers, the `clay:slot/<slot>`
        // wrappers, and the effects registry. Guest-visible ids never
        // name a QuickJS module directly, so raw layers cannot be
        // imported by guest code.
        let mut modules: Vec<(String, String)> = Vec::new();
        let mut contexts: HashMap<String, ImportContext> = HashMap::new();
        let mut guest_ids: HashSet<String> = HashSet::new();
        let mut head_vm_by_guest: HashMap<String, String> = HashMap::new();
        let mut helper_vm_by_owner: HashMap<(String, String), String> = HashMap::new();
        let mut slot_wrapper_by_guest: HashMap<String, String> = HashMap::new();
        let mut prev_bindings: Vec<(String, String)> = Vec::new();
        let mut slot_bindings: Vec<SlotBinding> = Vec::new();
        // Head VM names, for configured-set precedence.
        let mut head_vms: HashSet<String> = HashSet::new();
        let mut capabilities: HashMap<String, CapabilitySet> = HashMap::new();
        let mut layer_budgets: HashMap<String, usize> = HashMap::new();
        let mut slot_reachable_grants: HashMap<String, Vec<CapabilityGrant>> = HashMap::new();
        let mut importer_grants_by_vm: HashMap<String, Vec<CapabilityGrant>> = HashMap::new();
        let mut entries: HashMap<ModuleId, String> = HashMap::new();

        modules.push((
            PREV_REGISTRY_VM.to_string(),
            PREV_REGISTRY_SOURCE.to_string(),
        ));
        contexts.insert(PREV_REGISTRY_VM.to_string(), ImportContext::Registry);

        for (slot_id, chain) in stack.slot_chains() {
            guest_ids.insert(slot_id.as_str().to_string());
            let mut head_vm_for_slot: Option<String> = None;
            for (index, layer) in chain.iter().enumerate() {
                debug_assert_eq!(layer.module.language, Language::Js);
                let vm_name = layer.vm_name();
                let owner_key = match layer.kind {
                    LayerKind::Base => format!("base:{slot_id}"),
                    LayerKind::Declared | LayerKind::Replaces | LayerKind::Extends => format!(
                        "{}@{}",
                        layer.overlay.as_ref().expect("overlay layers carry a name"),
                        layer
                            .version
                            .as_ref()
                            .expect("overlay layers carry a version")
                    ),
                };
                let wrapper_vm = match layer.kind {
                    LayerKind::Extends => Some(prev_wrapper_vm(
                        layer.overlay.as_ref().expect("overlay layers carry a name"),
                        layer
                            .version
                            .as_ref()
                            .expect("overlay layers carry a version"),
                        slot_id,
                    )),
                    _ => None,
                };
                if let Some(wrapper) = &wrapper_vm {
                    let prev_vm = chain[index - 1].vm_name();
                    modules.push((wrapper.clone(), prev_wrapper_source(&prev_vm, wrapper)));
                    contexts.insert(wrapper.clone(), ImportContext::Wrapper);
                    prev_bindings.push((wrapper.clone(), prev_vm));
                }
                let is_head = index + 1 == chain.len();
                if is_head {
                    head_vms.insert(vm_name.clone());
                    head_vm_by_guest.insert(slot_id.as_str().to_string(), vm_name.clone());
                    entries.insert(slot_id.clone(), vm_name.clone());
                    head_vm_for_slot = Some(vm_name.clone());
                }
                let caps = self.resolve_layer_capabilities(
                    &vm_name,
                    slot_id,
                    is_head,
                    &layer.grants,
                    &effects,
                    override_capabilities,
                );
                capabilities.insert(vm_name.clone(), caps);
                layer_budgets.insert(vm_name.clone(), layer.budget);
                importer_grants_by_vm.insert(vm_name.clone(), layer.grants.clone());
                // Reachable grants of this slot: union across every
                // layer in its chain (see ResolverData docs).
                let reachable = slot_reachable_grants
                    .entry(slot_id.as_str().to_string())
                    .or_default();
                for grant in &layer.grants {
                    if !reachable.contains(grant) {
                        reachable.push(grant.clone());
                    }
                }
                modules.push((vm_name.clone(), layer.module.source.clone()));
                contexts.insert(
                    vm_name,
                    ImportContext::Slot {
                        guest_id: slot_id.as_str().to_string(),
                        owner_key,
                        wrapper_vm,
                    },
                );
            }
            // One `clay:slot/<slot>` wrapper per slot, bound to its
            // head layer (fixed for this composed stack).
            let head_vm = head_vm_for_slot.expect("every slot chain has a head layer");
            let wrapper_vm = slot_wrapper_vm(slot_id);
            modules.push((
                wrapper_vm.clone(),
                slot_wrapper_source(&head_vm, &wrapper_vm, slot_id.as_str()),
            ));
            contexts.insert(wrapper_vm.clone(), ImportContext::Wrapper);
            slot_wrapper_by_guest.insert(slot_id.as_str().to_string(), wrapper_vm.clone());
            slot_bindings.push(SlotBinding {
                wrapper_vm,
                slot: slot_id.clone(),
                head_vm,
            });
        }

        // Helper layers in activation order; the last one shipped for
        // a guest id is its flat-view head.
        let mut last_helper_vm: HashMap<String, String> = HashMap::new();
        for helper in stack.helpers() {
            debug_assert_eq!(helper.module.language, Language::Js);
            let vm_name = helper.vm_name();
            let owner_key = format!("{}@{}", helper.overlay, helper.version);
            guest_ids.insert(helper.module.id.as_str().to_string());
            helper_vm_by_owner.insert(
                (owner_key, helper.module.id.as_str().to_string()),
                vm_name.clone(),
            );
            last_helper_vm.insert(helper.module.id.as_str().to_string(), vm_name.clone());
            importer_grants_by_vm.insert(vm_name.clone(), helper.grants.clone());
            layer_budgets.insert(vm_name.clone(), helper.budget);
            modules.push((vm_name.clone(), helper.module.source.clone()));
            contexts.insert(
                vm_name.clone(),
                ImportContext::Helper {
                    guest_id: helper.module.id.as_str().to_string(),
                    owner_key: format!("{}@{}", helper.overlay, helper.version),
                },
            );
        }
        for (guest_id, vm_name) in &last_helper_vm {
            head_vms.insert(vm_name.clone());
            head_vm_by_guest.insert(guest_id.clone(), vm_name.clone());
            // A helper never shadows a slot's head entry for invoke
            // purposes unless the guest id is not a slot at all (the
            // flat view's last-wins only matters for import lookup,
            // handled by head_vm_by_guest above).
            let module_id = ModuleId::new(guest_id.as_str())
                .expect("helper guest id was validated at construction");
            entries.entry(module_id).or_insert_with(|| vm_name.clone());
        }
        // Helper capability sets, now that helper heads are known.
        for helper in stack.helpers() {
            let vm_name = helper.vm_name();
            let is_head = head_vms.contains(&vm_name);
            let caps = self.resolve_layer_capabilities(
                &vm_name,
                &helper.module.id,
                is_head,
                &helper.grants,
                &effects,
                override_capabilities,
            );
            capabilities.insert(vm_name, caps);
        }

        let all_vms: HashSet<String> = modules.iter().map(|(vm, _)| vm.clone()).collect();
        let resolver_data = Arc::new(ResolverData {
            contexts,
            guest_ids,
            head_vm_by_guest,
            helper_vm_by_owner,
            slot_wrapper_by_guest,
            slot_reachable_grants,
            importer_grants_by_vm,
            all_vms,
        });
        let sources: Arc<BTreeMap<String, String>> = Arc::new(modules.iter().cloned().collect());
        let spec_modules: Arc<Vec<(String, String)>> = Arc::new(modules);
        let spec = InstanceSpec {
            modules: spec_modules,
            sources,
            resolver_data,
            limits: limits.clone(),
        };

        // Build + evaluate the first instance: this is the load
        // validation — any failure yields no generation handle. An
        // invalid `clay:prev` import (base/replaces/helpers) fails
        // here as LoadFailed via the resolver.
        let first = build_instance(&spec).await.map_err(Error::LoadFailed)?;

        let id = GenerationId(self.next_generation.fetch_add(1, Ordering::SeqCst) + 1);
        Ok(Arc::new(QuickJsGeneration {
            id,
            entries: Arc::new(entries),
            capabilities: Arc::new(capabilities),
            layer_budgets: Arc::new(layer_budgets),
            prev_bindings: Arc::new(prev_bindings),
            slot_bindings: Arc::new(slot_bindings),
            schemas,
            effects_table: effects,
            limits,
            spec,
            pool: Mutex::new(vec![first]),
            inflight: AtomicUsize::new(0),
        }))
    }
}

impl Isolate for QuickJsIsolate {
    fn load(
        &self,
        stack: Arc<ModuleStack>,
        effects: EffectTable,
        limits: ResourceLimits,
    ) -> BoxFuture<'_, Result<Arc<dyn Generation>>> {
        Box::pin(async move { self.load_inner(stack, effects, limits, None).await })
    }

    fn load_with_layer_capabilities(
        &self,
        stack: Arc<ModuleStack>,
        effects: EffectTable,
        limits: ResourceLimits,
        layer_capabilities: &BTreeMap<String, CapabilitySet>,
    ) -> BoxFuture<'_, Result<Arc<dyn Generation>>> {
        // Clone the map so the future borrows only `&self`.
        let layer_capabilities = layer_capabilities.clone();
        Box::pin(async move {
            self.load_inner(stack, effects, limits, Some(&layer_capabilities))
                .await
        })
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

    fn resolver_data() -> ResolverData {
        let base_vm = "clay:base/main".to_string();
        let a_vm = "clay:layer/a@0.1.0/main".to_string();
        let b_vm = "clay:layer/b@0.1.0/main".to_string();
        let a_wrapper = "clay:prev-for/a@0.1.0/main".to_string();
        let b_wrapper = "clay:prev-for/b@0.1.0/main".to_string();
        let helper_vm = "clay:helper/a@0.1.0/helper".to_string();
        let other_vm = "clay:base/other".to_string();
        let mut contexts = HashMap::new();
        contexts.insert(
            base_vm.clone(),
            ImportContext::Slot {
                guest_id: "main".to_string(),
                owner_key: "base:main".to_string(),
                wrapper_vm: None,
            },
        );
        contexts.insert(
            a_vm.clone(),
            ImportContext::Slot {
                guest_id: "main".to_string(),
                owner_key: "a@0.1.0".to_string(),
                wrapper_vm: Some(a_wrapper.clone()),
            },
        );
        contexts.insert(
            b_vm.clone(),
            ImportContext::Slot {
                guest_id: "main".to_string(),
                owner_key: "b@0.1.0".to_string(),
                wrapper_vm: Some(b_wrapper.clone()),
            },
        );
        contexts.insert(
            helper_vm.clone(),
            ImportContext::Helper {
                guest_id: "helper".to_string(),
                owner_key: "a@0.1.0".to_string(),
            },
        );
        contexts.insert(a_wrapper.clone(), ImportContext::Wrapper);
        contexts.insert(b_wrapper.clone(), ImportContext::Wrapper);
        contexts.insert("clay:slot-for/main".to_string(), ImportContext::Wrapper);
        contexts.insert("clay:slot-for/other".to_string(), ImportContext::Wrapper);
        contexts.insert(PREV_REGISTRY_VM.to_string(), ImportContext::Registry);
        contexts.insert(
            other_vm.clone(),
            ImportContext::Slot {
                guest_id: "other".to_string(),
                owner_key: "base:other".to_string(),
                wrapper_vm: None,
            },
        );
        let all_vms: HashSet<String> = contexts.keys().cloned().collect();
        // Every importer and both slots' reachable sets hold `exec`,
        // so the subset check passes for the resolution tests below.
        let exec = CapabilityGrant::new(
            clay_core::EffectName::new("exec").unwrap(),
            serde_json::json!(null),
        );
        ResolverData {
            contexts,
            guest_ids: ids(&["main", "helper", "other"]),
            head_vm_by_guest: HashMap::from([
                ("main".to_string(), b_vm.clone()),
                ("helper".to_string(), helper_vm.clone()),
                ("other".to_string(), other_vm.clone()),
            ]),
            helper_vm_by_owner: HashMap::from([(
                ("a@0.1.0".to_string(), "helper".to_string()),
                helper_vm.clone(),
            )]),
            slot_wrapper_by_guest: HashMap::from([
                ("main".to_string(), "clay:slot-for/main".to_string()),
                ("other".to_string(), "clay:slot-for/other".to_string()),
            ]),
            slot_reachable_grants: HashMap::from([
                ("main".to_string(), vec![exec.clone()]),
                ("other".to_string(), vec![exec.clone()]),
            ]),
            importer_grants_by_vm: HashMap::from([
                ("clay:base/main".to_string(), vec![exec.clone()]),
                ("clay:layer/a@0.1.0/main".to_string(), vec![exec.clone()]),
                ("clay:layer/b@0.1.0/main".to_string(), vec![exec.clone()]),
                ("clay:helper/a@0.1.0/helper".to_string(), vec![exec]),
            ]),
            all_vms,
        }
    }

    #[test]
    fn clay_prev_resolves_per_importing_extends_layer_only() {
        let data = resolver_data();
        // Extends layers get their own wrapper.
        assert_eq!(
            resolve_import("clay:layer/a@0.1.0/main", "clay:prev", &data).unwrap(),
            "clay:prev-for/a@0.1.0/main"
        );
        assert_eq!(
            resolve_import("clay:layer/b@0.1.0/main", "clay:prev", &data).unwrap(),
            "clay:prev-for/b@0.1.0/main"
        );
        // Base and helper modules may never import it.
        for importer in ["clay:base/main", "clay:helper/a@0.1.0/helper"] {
            let err = resolve_import(importer, "clay:prev", &data).unwrap_err();
            assert!(err.contains("InvalidPrevImport"), "got {err}");
        }
        // Wrappers may import host-declared layers/registry only.
        assert_eq!(
            resolve_import(
                "clay:prev-for/b@0.1.0/main",
                "clay:layer/a@0.1.0/main",
                &data
            )
            .unwrap(),
            "clay:layer/a@0.1.0/main"
        );
        assert_eq!(
            resolve_import("clay:prev-for/b@0.1.0/main", PREV_REGISTRY_VM, &data).unwrap(),
            PREV_REGISTRY_VM
        );
        assert!(resolve_import("clay:prev-for/b@0.1.0/main", "main", &data).is_err());
    }

    #[test]
    fn guest_imports_map_to_same_owner_helper_or_head_layer() {
        let data = resolver_data();
        // Same-owner helper wins for A; relative form works too.
        assert_eq!(
            resolve_import("clay:layer/a@0.1.0/main", "./helper", &data).unwrap(),
            "clay:helper/a@0.1.0/helper"
        );
        // Another slot resolves to that slot's head layer.
        assert_eq!(
            resolve_import("clay:base/main", "other", &data).unwrap(),
            "clay:base/other"
        );
        // Bare guest ids from layers without the helper use the head.
        assert_eq!(
            resolve_import("clay:layer/b@0.1.0/main", "helper", &data).unwrap(),
            "clay:helper/a@0.1.0/helper"
        );
        // Raw internal VM names are never guest-importable.
        for specifier in ["clay:base/main", "clay:prev-registry"] {
            assert!(
                resolve_import("clay:layer/a@0.1.0/main", specifier, &data).is_err(),
                "expected {specifier:?} rejected"
            );
        }
        // Host-initiated imports (empty base) may name declared VMs.
        assert_eq!(
            resolve_import("", "clay:base/main", &data).unwrap(),
            "clay:base/main"
        );
        assert!(resolve_import("", "main", &data).is_err());
    }

    #[test]
    fn clay_slot_resolves_to_target_slot_wrapper() {
        let data = resolver_data();
        // Any slot or helper layer may call another (or its own) slot.
        for importer in [
            "clay:base/main",
            "clay:layer/a@0.1.0/main",
            "clay:helper/a@0.1.0/helper",
        ] {
            assert_eq!(
                resolve_import(importer, "clay:slot/other", &data).unwrap(),
                "clay:slot-for/other"
            );
            assert_eq!(
                resolve_import(importer, "clay:slot/main", &data).unwrap(),
                "clay:slot-for/main"
            );
        }
        // Missing slots, helper ids (not slots), and malformed targets
        // are rejected.
        for specifier in [
            "clay:slot/ghost",
            "clay:slot/helper",
            "clay:slot/",
            "clay:slot",
            "clay:slot/../main",
            "clay:slot//main",
            "clay:slot/./main",
            "clay:slot/other?x",
        ] {
            let err = resolve_import("clay:base/main", specifier, &data).unwrap_err();
            assert!(
                err.contains("clay:slot"),
                "expected {specifier:?} rejected as clay:slot, got {err}"
            );
        }
        // Wrappers and the registry may not import `clay:slot/...`, and
        // raw wrapper VM names are never guest-importable.
        assert!(resolve_import("clay:prev-for/b@0.1.0/main", "clay:slot/other", &data).is_err());
        assert!(resolve_import(PREV_REGISTRY_VM, "clay:slot/other", &data).is_err());
        assert!(resolve_import("clay:base/main", "clay:slot-for/other", &data).is_err());
    }

    #[test]
    fn clay_slot_import_requires_capability_subset() {
        let mut data = resolver_data();
        // Zero-grant importer (`[]`) cannot import a target whose
        // reachable grants include `exec` (union across its chain,
        // here simulated directly): capability escalation.
        data.importer_grants_by_vm
            .insert("clay:base/main".to_string(), vec![]);
        let err = resolve_import("clay:base/main", "clay:slot/other", &data).unwrap_err();
        assert!(err.contains("capability escalation"), "got {err}");
        assert!(err.contains("'exec'"), "got {err}");
        assert!(err.contains("'other'"), "got {err}");
        assert!(err.contains("clay:base/main"), "got {err}");
        // Granted importer (`{exec}`) importing a zero-grant callee
        // (`[] ⊆ {exec}`) still resolves.
        data.slot_reachable_grants
            .insert("other".to_string(), vec![]);
        assert_eq!(
            resolve_import("clay:base/main", "clay:slot/other", &data).unwrap(),
            "clay:slot-for/other"
        );
        // Zero-grant importer importing a zero-grant callee
        // (`[] ⊆ []`) still resolves.
        data.slot_reachable_grants
            .insert("other".to_string(), vec![]);
        assert_eq!(
            resolve_import("clay:base/main", "clay:slot/other", &data).unwrap(),
            "clay:slot-for/other"
        );
    }
}
