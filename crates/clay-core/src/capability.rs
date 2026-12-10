//! Capabilities, effect specifications, and the capability-checked
//! [`EffectTable`] (invariants I1, I2, I5).
//!
//! Visibility of an effect does not grant authority to use it: every call
//! re-checks registration, the caller's capability, an exact-match
//! constraint, and the per-run budget before the handler runs.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, RwLock};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{Error, Result};
use crate::ids::{CapabilityId, EffectName};

/// An explicit grant for one effect under one exact constraint.
///
/// There are no wildcards: a grant authorizes exactly this effect with
/// exactly this constraint value.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CapabilityGrant {
    pub effect: EffectName,
    pub constraint: Value,
}

impl CapabilityGrant {
    pub fn new(effect: EffectName, constraint: Value) -> Self {
        Self { effect, constraint }
    }
}

/// The capabilities and grants a caller (a layer, an invocation) holds.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CapabilitySet {
    capabilities: Vec<CapabilityId>,
    grants: Vec<CapabilityGrant>,
}

impl CapabilitySet {
    pub fn new(capabilities: Vec<CapabilityId>, grants: Vec<CapabilityGrant>) -> Self {
        Self {
            capabilities,
            grants,
        }
    }

    pub fn empty() -> Self {
        Self::default()
    }

    /// Add a capability id (builder style; duplicates are ignored).
    pub fn with_capability(mut self, capability: CapabilityId) -> Self {
        if !self.capabilities.contains(&capability) {
            self.capabilities.push(capability);
        }
        self
    }

    /// Add a grant (builder style; duplicates are ignored).
    pub fn with_grant(mut self, grant: CapabilityGrant) -> Self {
        if !self.grants.contains(&grant) {
            self.grants.push(grant);
        }
        self
    }

    pub fn capabilities(&self) -> &[CapabilityId] {
        &self.capabilities
    }

    pub fn grants(&self) -> &[CapabilityGrant] {
        &self.grants
    }

    pub fn has_capability(&self, capability: &CapabilityId) -> bool {
        self.capabilities.contains(capability)
    }

    pub fn grant_for(&self, effect: &EffectName) -> Option<&CapabilityGrant> {
        self.grants.iter().find(|g| &g.effect == effect)
    }

    pub fn is_empty(&self) -> bool {
        self.capabilities.is_empty() && self.grants.is_empty()
    }

    /// Build the effective capability set for one layer from candidate
    /// grants: keep only grants whose effect is registered in `effects`
    /// (slot grant ∩ overlay-declared ∩ registered effects), and take the
    /// required capability id for each kept grant from its effect spec.
    pub fn from_registered_grants(grants: &[CapabilityGrant], effects: &EffectTable) -> Self {
        let mut set = Self::empty();
        for grant in grants {
            if let Some(spec) = effects.spec(&grant.effect) {
                set = set
                    .with_capability(spec.required_capability)
                    .with_grant(grant.clone());
            }
        }
        set
    }
}

/// How dropping an overlay relates to effects already performed (I5).
/// Rollback of definitions never undoes external effects; the effect
/// implementation owns idempotency, compensation, or the explicit
/// non-rollbackable marking.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RollbackClass {
    Idempotent,
    Compensating,
    NonRollbackable,
}

/// Static description of one registered effect primitive.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EffectSpec {
    pub name: EffectName,
    pub required_capability: CapabilityId,
    pub input_schema: Value,
    pub output_schema: Value,
    pub rollback: RollbackClass,
}

impl EffectSpec {
    pub fn new(
        name: EffectName,
        required_capability: CapabilityId,
        input_schema: Value,
        output_schema: Value,
        rollback: RollbackClass,
    ) -> Self {
        Self {
            name,
            required_capability,
            input_schema,
            output_schema,
            rollback,
        }
    }
}

/// A boxed, `Send` future: the executor-agnostic async return type
/// used across the substrate traits (no `async fn` in traits, so the
/// traits stay dyn-compatible and clay-core stays executor-free).
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// An effect implementation — the only code with real authority.
///
/// `call` is async (via [`BoxFuture`]): a handler may await on its own
/// host resources (a pending network/DB future, a re-entrant
/// `Runtime::invoke`, …) before producing its JSON result.
pub trait EffectHandler: Send + Sync + 'static {
    fn call(&self, input: Value) -> BoxFuture<'_, Result<Value>>;
}

/// Synchronous-handler adapter: wraps a plain
/// `Fn(Value) -> Result<Value>` closure as an [`EffectHandler`].
/// Plain closures (and function pointers) get the same adaptation
/// automatically via the blanket impl below, so synchronous handlers
/// stay ergonomic (`Arc::new(|input| …)`); this named wrapper is for
/// call sites that prefer an explicit type.
pub struct SyncEffectHandler<F>(pub F);

impl<F> SyncEffectHandler<F> {
    pub fn new(handler: F) -> Self {
        Self(handler)
    }
}

impl<F> EffectHandler for SyncEffectHandler<F>
where
    F: Fn(Value) -> Result<Value> + Send + Sync + 'static,
{
    fn call(&self, input: Value) -> BoxFuture<'_, Result<Value>> {
        let handler = &self.0;
        Box::pin(async move { handler(input) })
    }
}

/// Alias for [`SyncEffectHandler`].
pub type FnHandler<F> = SyncEffectHandler<F>;

/// Alias for [`SyncEffectHandler`].
pub type SyncFnHandler<F> = SyncEffectHandler<F>;

impl<F> EffectHandler for F
where
    F: Fn(Value) -> Result<Value> + Send + Sync + 'static,
{
    fn call(&self, input: Value) -> BoxFuture<'_, Result<Value>> {
        Box::pin(async move { self(input) })
    }
}

/// Explicit asynchronous-handler wrapper: `F` returns the handler's
/// future (typically an `async move` block).
pub struct AsyncEffectHandler<F>(pub F);

impl<F> AsyncEffectHandler<F> {
    pub fn new(handler: F) -> Self {
        Self(handler)
    }
}

impl<F, Fut> EffectHandler for AsyncEffectHandler<F>
where
    F: Fn(Value) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<Value>> + Send + 'static,
{
    fn call(&self, input: Value) -> BoxFuture<'_, Result<Value>> {
        Box::pin((self.0)(input))
    }
}

/// Wrap a synchronous closure as an [`EffectHandler`].
pub fn sync_effect_handler<F>(handler: F) -> Arc<dyn EffectHandler>
where
    F: Fn(Value) -> Result<Value> + Send + Sync + 'static,
{
    Arc::new(FnHandler::new(handler))
}

/// Wrap an async closure (returning a future) as an [`EffectHandler`].
pub fn async_effect_handler<F, Fut>(handler: F) -> Arc<dyn EffectHandler>
where
    F: Fn(Value) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<Value>> + Send + 'static,
{
    Arc::new(AsyncEffectHandler::new(handler))
}

/// std-only `block_on` for tests (single future, thread park/unpark
/// waker; no executor dependency). Futures that need a real executor
/// (timers, spawning) require the host's runtime instead.
#[cfg(any(test, feature = "testing"))]
pub fn block_on<F: Future>(future: F) -> F::Output {
    use std::task::{Context, Poll, Wake, Waker};

    struct ThreadParker(std::thread::Thread);

    impl Wake for ThreadParker {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
    }

    let mut future = Box::pin(future);
    let waker = Waker::from(Arc::new(ThreadParker(std::thread::current())));
    let mut context = Context::from_waker(&waker);
    loop {
        match future.as_mut().poll(&mut context) {
            Poll::Ready(output) => return output,
            Poll::Pending => std::thread::park(),
        }
    }
}

/// One entry in the minimal per-run call log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CallLogEntry {
    /// 1-based sequence number within the run.
    pub seq: u64,
    pub effect: EffectName,
}

#[derive(Default)]
struct Registry {
    specs: HashMap<EffectName, EffectSpec>,
    handlers: HashMap<EffectName, Arc<dyn EffectHandler>>,
}

#[derive(Default)]
struct CallState {
    count: usize,
    log: Vec<CallLogEntry>,
}

struct EffectTableInner {
    registry: RwLock<Registry>,
    budget: usize,
    calls: Mutex<CallState>,
}

/// Registry of effect primitives plus the per-run budget and call log.
///
/// Cloning is cheap (shared interior state); clones share the budget
/// counter and log, which is what makes a table usable as the single
/// injected effects object for a generation.
#[derive(Clone)]
pub struct EffectTable {
    inner: Arc<EffectTableInner>,
}

impl EffectTable {
    /// A table allowing at most `budget` handler invocations per run.
    pub fn new(budget: usize) -> Self {
        Self {
            inner: Arc::new(EffectTableInner {
                registry: RwLock::new(Registry::default()),
                budget,
                calls: Mutex::new(CallState::default()),
            }),
        }
    }

    pub fn budget(&self) -> usize {
        self.inner.budget
    }

    /// Register an effect. Registering the same name twice is an error.
    pub fn register(&self, spec: EffectSpec, handler: Arc<dyn EffectHandler>) -> Result<()> {
        let name = spec.name.clone();
        let mut registry = self
            .inner
            .registry
            .write()
            .expect("effect registry lock poisoned");
        if registry.specs.contains_key(&name) {
            return Err(Error::DuplicateEffect(name));
        }
        registry.specs.insert(name.clone(), spec);
        registry.handlers.insert(name, handler);
        Ok(())
    }

    pub fn spec(&self, effect: &EffectName) -> Option<EffectSpec> {
        self.inner
            .registry
            .read()
            .expect("effect registry lock poisoned")
            .specs
            .get(effect)
            .cloned()
    }

    /// Call an effect on behalf of `caller`, checking on every call:
    /// effect registered → caller holds its capability → a grant for the
    /// effect exists → presented constraint exact-matches the grant →
    /// per-run budget not exhausted → run the handler.
    ///
    /// Calls that pass the capability/constraint/budget gates are counted
    /// and logged before the handler runs (including handlers that then
    /// return an error). Denied calls are neither counted nor logged.
    /// No lock is held across the handler's `.await`.
    pub async fn call(
        &self,
        caller: &CapabilitySet,
        effect: &EffectName,
        constraint: &Value,
        input: Value,
    ) -> Result<Value> {
        let (spec, handler) = {
            let registry = self
                .inner
                .registry
                .read()
                .expect("effect registry lock poisoned");
            let Some(spec) = registry.specs.get(effect) else {
                return Err(Error::UnknownEffect(effect.clone()));
            };
            let handler = registry
                .handlers
                .get(effect)
                .expect("handler missing for registered spec")
                .clone();
            (spec.clone(), handler)
        };

        if !caller.has_capability(&spec.required_capability) {
            return Err(Error::CapabilityDenied {
                effect: effect.clone(),
                required: spec.required_capability,
            });
        }
        let grant = caller
            .grant_for(effect)
            .ok_or_else(|| Error::CapabilityDenied {
                effect: effect.clone(),
                required: spec.required_capability.clone(),
            })?;
        if grant.constraint != *constraint {
            return Err(Error::ConstraintMismatch {
                effect: effect.clone(),
            });
        }

        {
            let mut calls = self.inner.calls.lock().expect("call log lock poisoned");
            if calls.count >= self.inner.budget {
                return Err(Error::BudgetExhausted {
                    limit: self.inner.budget,
                });
            }
            calls.count += 1;
            let seq = calls.count as u64;
            calls.log.push(CallLogEntry {
                seq,
                effect: effect.clone(),
            });
        }

        handler.call(input).await
    }

    /// Number of calls that passed all gates in this run.
    pub fn call_count(&self) -> usize {
        self.inner
            .calls
            .lock()
            .expect("call log lock poisoned")
            .count
    }

    /// Minimal in-memory log of calls that passed all gates in this run
    /// (not a ring buffer).
    pub fn call_log(&self) -> Vec<CallLogEntry> {
        self.inner
            .calls
            .lock()
            .expect("call log lock poisoned")
            .log
            .clone()
    }

    /// Specs of every registered effect, sorted by effect name.
    pub fn specs(&self) -> Vec<EffectSpec> {
        let mut specs: Vec<EffectSpec> = self
            .inner
            .registry
            .read()
            .expect("effect registry lock poisoned")
            .specs
            .values()
            .cloned()
            .collect();
        specs.sort_by(|a, b| a.name.cmp(&b.name));
        specs
    }

    /// A new table over the same registry (specs and handlers) with a
    /// fresh budget counter and call log, keeping this table's budget.
    /// Clones share state; forks do not — the `Runtime` loads each
    /// generation with a fork so one generation cannot exhaust another
    /// generation's budget.
    pub fn fork(&self) -> Self {
        self.fork_with_budget(self.budget())
    }

    /// [`EffectTable::fork`] with an explicit budget.
    pub fn fork_with_budget(&self, budget: usize) -> Self {
        let registry = self
            .inner
            .registry
            .read()
            .expect("effect registry lock poisoned");
        Self {
            inner: Arc::new(EffectTableInner {
                registry: RwLock::new(Registry {
                    specs: registry.specs.clone(),
                    handlers: registry.handlers.clone(),
                }),
                budget,
                calls: Mutex::new(CallState::default()),
            }),
        }
    }

    /// A fork whose handlers are stubs returning JSON `null`, with the
    /// same specs and budget. Used to run declared admission tests with
    /// mock effects: the specs (names, required capabilities, schemas)
    /// stay visible to capability checks, but no real handler code runs.
    pub fn mock_fork(&self) -> Self {
        let registry = self
            .inner
            .registry
            .read()
            .expect("effect registry lock poisoned");
        let mut handlers: HashMap<EffectName, Arc<dyn EffectHandler>> = HashMap::new();
        for name in registry.specs.keys() {
            handlers.insert(
                name.clone(),
                Arc::new(|_input: Value| Ok(Value::Null)) as Arc<dyn EffectHandler>,
            );
        }
        Self {
            inner: Arc::new(EffectTableInner {
                registry: RwLock::new(Registry {
                    specs: registry.specs.clone(),
                    handlers,
                }),
                budget: self.budget(),
                calls: Mutex::new(CallState::default()),
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::ids::{CapabilityId, EffectName};

    fn echo_spec() -> EffectSpec {
        EffectSpec::new(
            EffectName::new("echo").unwrap(),
            CapabilityId::new("echo-cap").unwrap(),
            json!(null),
            json!(null),
            RollbackClass::Idempotent,
        )
    }

    fn echo_table(budget: usize) -> EffectTable {
        let table = EffectTable::new(budget);
        table
            .register(echo_spec(), Arc::new(|input: Value| Ok(input)))
            .unwrap();
        table
    }

    fn authorized_caller() -> CapabilitySet {
        CapabilitySet::empty()
            .with_capability(CapabilityId::new("echo-cap").unwrap())
            .with_grant(CapabilityGrant::new(
                EffectName::new("echo").unwrap(),
                json!({"prefix": "hi"}),
            ))
    }

    #[test]
    fn missing_capability_is_denied() {
        block_on(async {
            let table = echo_table(100);
            let effect = EffectName::new("echo").unwrap();
            // No capability at all.
            let caller = CapabilitySet::empty().with_grant(CapabilityGrant::new(
                effect.clone(),
                json!({"prefix": "hi"}),
            ));
            assert!(matches!(
                table
                    .call(&caller, &effect, &json!({"prefix": "hi"}), json!(1))
                    .await,
                Err(Error::CapabilityDenied { .. })
            ));
            // Capability held, but no grant for the effect.
            let caller =
                CapabilitySet::empty().with_capability(CapabilityId::new("echo-cap").unwrap());
            assert!(matches!(
                table
                    .call(&caller, &effect, &json!({"prefix": "hi"}), json!(1))
                    .await,
                Err(Error::CapabilityDenied { .. })
            ));
            assert_eq!(table.call_count(), 0);
        });
    }

    #[test]
    fn constraint_mismatch_is_denied() {
        block_on(async {
            let table = echo_table(100);
            let effect = EffectName::new("echo").unwrap();
            assert!(matches!(
                table
                    .call(
                        &authorized_caller(),
                        &effect,
                        &json!({"prefix": "bye"}),
                        json!(1)
                    )
                    .await,
                Err(Error::ConstraintMismatch { .. })
            ));
            assert_eq!(table.call_count(), 0);
        });
    }

    #[test]
    fn call_within_budget_succeeds_and_is_logged() {
        block_on(async {
            let table = echo_table(100);
            let effect = EffectName::new("echo").unwrap();
            let result = table
                .call(
                    &authorized_caller(),
                    &effect,
                    &json!({"prefix": "hi"}),
                    json!({"a": 1}),
                )
                .await
                .unwrap();
            assert_eq!(result, json!({"a": 1}));
            assert_eq!(table.call_count(), 1);
            assert_eq!(
                table.call_log(),
                vec![CallLogEntry {
                    seq: 1,
                    effect: effect.clone()
                }]
            );
        });
    }

    #[test]
    fn call_beyond_budget_is_denied() {
        block_on(async {
            let table = echo_table(100);
            let effect = EffectName::new("echo").unwrap();
            let caller = authorized_caller();
            for _ in 0..100 {
                table
                    .call(&caller, &effect, &json!({"prefix": "hi"}), json!(null))
                    .await
                    .unwrap();
            }
            assert!(matches!(
                table
                    .call(&caller, &effect, &json!({"prefix": "hi"}), json!(null))
                    .await,
                Err(Error::BudgetExhausted { limit: 100 })
            ));
            assert_eq!(table.call_count(), 100);
            assert_eq!(table.call_log().len(), 100);
        });
    }

    #[test]
    fn unknown_effect_and_duplicate_registration_are_errors() {
        block_on(async {
            let table = echo_table(10);
            let effect = EffectName::new("nope").unwrap();
            assert!(matches!(
                table
                    .call(&authorized_caller(), &effect, &json!(null), json!(null))
                    .await,
                Err(Error::UnknownEffect(_))
            ));
            assert!(matches!(
                table.register(echo_spec(), Arc::new(|input: Value| Ok(input))),
                Err(Error::DuplicateEffect(_))
            ));
        });
    }

    #[test]
    fn clones_share_budget_and_log() {
        block_on(async {
            let table = echo_table(1);
            let clone = table.clone();
            let effect = EffectName::new("echo").unwrap();
            let caller = authorized_caller();
            clone
                .call(&caller, &effect, &json!({"prefix": "hi"}), json!(1))
                .await
                .unwrap();
            assert!(matches!(
                table
                    .call(&caller, &effect, &json!({"prefix": "hi"}), json!(1))
                    .await,
                Err(Error::BudgetExhausted { .. })
            ));
            assert_eq!(table.call_log().len(), 1);
        });
    }

    #[test]
    fn forks_have_fresh_state_and_their_own_budget() {
        block_on(async {
            let table = echo_table(100);
            let effect = EffectName::new("echo").unwrap();
            let caller = authorized_caller();
            let fork = table.fork_with_budget(1);
            fork.call(&caller, &effect, &json!({"prefix": "hi"}), json!(1))
                .await
                .unwrap();
            assert!(matches!(
                fork.call(&caller, &effect, &json!({"prefix": "hi"}), json!(2))
                    .await,
                Err(Error::BudgetExhausted { limit: 1 })
            ));
            // The original table's counter and log are untouched.
            assert_eq!(table.call_count(), 0);
            assert_eq!(fork.call_count(), 1);
            assert_eq!(fork.budget(), 1);
            assert_eq!(table.fork().budget(), 100);
        });
    }

    #[test]
    fn mock_fork_stubs_handlers_but_keeps_specs() {
        block_on(async {
            let table = echo_table(100);
            let mock = table.mock_fork();
            assert_eq!(mock.specs(), table.specs());
            let effect = EffectName::new("echo").unwrap();
            let caller = authorized_caller();
            assert_eq!(
                mock.call(&caller, &effect, &json!({"prefix": "hi"}), json!({"x": 1}))
                    .await
                    .unwrap(),
                json!(null)
            );
            // The real handler is unaffected by calls through the mock fork.
            assert_eq!(
                table
                    .call(&caller, &effect, &json!({"prefix": "hi"}), json!({"x": 1}))
                    .await
                    .unwrap(),
                json!({"x": 1})
            );
            assert_eq!(mock.call_count(), 1);
            assert_eq!(table.call_count(), 1);
        });
    }

    #[test]
    fn from_registered_grants_filters_unregistered_effects() {
        let table = echo_table(100);
        let grants = vec![
            CapabilityGrant::new(EffectName::new("echo").unwrap(), json!({"prefix": "hi"})),
            CapabilityGrant::new(EffectName::new("ghost").unwrap(), json!(null)),
        ];
        let set = CapabilitySet::from_registered_grants(&grants, &table);
        assert!(set.has_capability(&CapabilityId::new("echo-cap").unwrap()));
        assert_eq!(set.grants().len(), 1);
        assert_eq!(set.grants()[0].effect, EffectName::new("echo").unwrap());
        assert!(CapabilitySet::from_registered_grants(&[], &table).is_empty());
    }
}
