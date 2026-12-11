//! `MockIsolate`: a test-only [`Isolate`] backend (feature `testing`,
//! also available in this crate's own tests).
//!
//! "Guest modules" are Rust closures registered per module id. A closure
//! receives only the injected [`EffectTable`] and the host
//! [`CapabilitySet`]: the outside world is reachable exclusively through
//! capability-checked effect calls. Loading snapshots the registered
//! handlers for the stack's modules; a module with no registered handler
//! fails the load with [`Error::LoadFailed`] before any handle exists.
//! Memory/wall-time limits are not enforced by the mock; the host
//! effect-call budget lives on the injected table, and each layer's
//! own budget (from the stack) is enforced per invoke on that layer's
//! calls via a layer-scoped fork of the table.
//!
//! Handlers come in two shapes: synchronous closures via
//! [`MockIsolate::register`] (`Fn(&EffectTable, &CapabilitySet, Value)
//! -> Result<Value>`), and async closures via
//! [`MockIsolate::register_async`] (owned arguments, returning a
//! future one may `.await` effect calls inside).

use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};

use serde_json::Value;

use crate::capability::{BoxFuture, CapabilitySet, EffectTable};
use crate::error::{Error, Result};
use crate::ids::{GenerationId, ModuleId};
use crate::isolate::{Generation, Isolate, ResourceLimits};
use crate::manifest::ModuleStack;

/// A mock guest module in async form:
/// `(effects, capabilities, input) -> future<output>`. The arguments
/// are owned clones so the returned future is `'static`.
pub type MockHandlerFn = Arc<
    dyn Fn(EffectTable, CapabilitySet, Value) -> BoxFuture<'static, Result<Value>>
        + Send
        + Sync
        + 'static,
>;

/// Test-only isolate running registered Rust closures.
pub struct MockIsolate {
    capabilities: CapabilitySet,
    handlers: RwLock<HashMap<ModuleId, MockHandlerFn>>,
    next_generation: AtomicU64,
}

impl MockIsolate {
    pub fn new(capabilities: CapabilitySet) -> Self {
        Self {
            capabilities,
            handlers: RwLock::new(HashMap::new()),
            next_generation: AtomicU64::new(0),
        }
    }

    /// Register (or replace) the synchronous closure serving `module`.
    /// Already-loaded generations keep their snapshot; the replacement
    /// applies to the next `load`.
    pub fn register<F>(&self, module: ModuleId, handler: F)
    where
        F: Fn(&EffectTable, &CapabilitySet, Value) -> Result<Value> + Send + Sync + 'static,
    {
        let handler: MockHandlerFn = Arc::new(move |effects, caps, input| {
            let result = handler(&effects, &caps, input);
            Box::pin(async move { result })
        });
        self.handlers
            .write()
            .expect("mock handler lock poisoned")
            .insert(module, handler);
    }

    /// Register (or replace) the asynchronous closure serving
    /// `module`: it receives owned [`EffectTable`]/[`CapabilitySet`]
    /// clones and the input, and returns a future (e.g. an
    /// `async move` block) that may await effect calls.
    pub fn register_async<F, Fut>(&self, module: ModuleId, handler: F)
    where
        F: Fn(EffectTable, CapabilitySet, Value) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Value>> + Send + 'static,
    {
        let handler: MockHandlerFn =
            Arc::new(move |effects, caps, input| Box::pin(handler(effects, caps, input)));
        self.handlers
            .write()
            .expect("mock handler lock poisoned")
            .insert(module, handler);
    }

    pub fn capabilities(&self) -> &CapabilitySet {
        &self.capabilities
    }
}

impl MockIsolate {
    fn load_inner(
        &self,
        stack: Arc<ModuleStack>,
        effects: EffectTable,
        limits: ResourceLimits,
        layer_capabilities: Option<&BTreeMap<String, CapabilitySet>>,
    ) -> Result<Arc<dyn Generation>> {
        let _ = limits; // mock enforces no memory/wall limits; budget is on the table
        let handlers: HashMap<ModuleId, MockHandlerFn> = {
            let registered = self.handlers.read().expect("mock handler lock poisoned");
            let mut snapshot: HashMap<ModuleId, MockHandlerFn> = HashMap::new();
            for module_id in stack.modules().keys() {
                match registered.get(module_id) {
                    Some(handler) => {
                        snapshot.insert(module_id.clone(), handler.clone());
                    }
                    None => {
                        return Err(Error::LoadFailed(format!(
                            "no mock handler registered for module '{module_id}'"
                        )));
                    }
                }
            }
            snapshot
        };
        // Per-layer capability sets keyed by layer VM name: the
        // constructor set for every layer on the plain path, the
        // caller's per-layer sets on the Runtime path (missing entries
        // get an empty set). Guest entry ids resolve to their head
        // layer's VM name (the mock serves the head handler; real
        // `clay:prev` chain execution is an isolate concern).
        let mut capabilities: HashMap<String, CapabilitySet> = HashMap::new();
        let layer_vms: Vec<String> = stack
            .slot_chains()
            .values()
            .flat_map(|chain| chain.iter().map(|layer| layer.vm_name()))
            .chain(stack.helpers().iter().map(|helper| helper.vm_name()))
            .collect();
        for vm_name in &layer_vms {
            let caps = match layer_capabilities {
                Some(map) => map.get(vm_name).cloned().unwrap_or_default(),
                None => self.capabilities.clone(),
            };
            capabilities.insert(vm_name.clone(), caps);
        }
        let mut entries: HashMap<ModuleId, String> = HashMap::new();
        for module_id in stack.modules().keys() {
            if let Some(vm_name) = stack.vm_name_for_entry(module_id) {
                entries.insert(module_id.clone(), vm_name);
            }
        }
        // Per-layer budgets keyed by layer VM name (slot layers and
        // helpers), enforced per invoke on the entry layer's calls.
        let mut layer_budgets: HashMap<String, usize> = HashMap::new();
        for chain in stack.slot_chains().values() {
            for layer in chain {
                layer_budgets.insert(layer.vm_name(), layer.budget);
            }
        }
        for helper in stack.helpers() {
            layer_budgets.insert(helper.vm_name(), helper.budget);
        }
        let id = GenerationId(self.next_generation.fetch_add(1, Ordering::SeqCst) + 1);
        Ok(Arc::new(MockGeneration {
            id,
            handlers: Arc::new(handlers),
            effects,
            capabilities: Arc::new(capabilities),
            entries: Arc::new(entries),
            layer_budgets: Arc::new(layer_budgets),
            inflight: AtomicUsize::new(0),
        }))
    }
}

impl Isolate for MockIsolate {
    fn load(
        &self,
        stack: Arc<ModuleStack>,
        effects: EffectTable,
        limits: ResourceLimits,
    ) -> BoxFuture<'_, Result<Arc<dyn Generation>>> {
        Box::pin(async move { self.load_inner(stack, effects, limits, None) })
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
        Box::pin(async move { self.load_inner(stack, effects, limits, Some(&layer_capabilities)) })
    }
}

struct MockGeneration {
    id: GenerationId,
    handlers: Arc<HashMap<ModuleId, MockHandlerFn>>,
    effects: EffectTable,
    /// Per-layer capability sets keyed by layer VM name.
    capabilities: Arc<HashMap<String, CapabilitySet>>,
    /// Guest entry id → head layer VM name.
    entries: Arc<HashMap<ModuleId, String>>,
    /// Layer VM name → that layer's own effect-call budget.
    layer_budgets: Arc<HashMap<String, usize>>,
    inflight: AtomicUsize,
}

struct InflightGuard<'a>(&'a AtomicUsize);

impl Drop for InflightGuard<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Generation for MockGeneration {
    fn id(&self) -> GenerationId {
        self.id
    }

    fn invoke(&self, entry: &ModuleId, input: Value) -> BoxFuture<'_, Result<Value>> {
        let Some(handler) = self.handlers.get(entry).cloned() else {
            let entry = entry.clone();
            return Box::pin(async move { Err(Error::ModuleNotFound(entry)) });
        };
        let vm_name = self
            .entries
            .get(entry)
            .expect("entry resolved above")
            .clone();
        let caps = self
            .capabilities
            .get(&vm_name)
            .expect("capabilities snapshotted for every stack layer")
            .clone();
        // Layer-scoped budget: this entry layer's calls this invoke
        // are capped by its own budget (and the host table ceiling),
        // never by unrelated layers' budgets in the stack.
        let effects = match self.layer_budgets.get(&vm_name) {
            Some(budget) => self
                .effects
                .fork_with_budget(self.effects.budget().min(*budget)),
            None => self.effects.clone(),
        };
        Box::pin(async move {
            self.inflight.fetch_add(1, Ordering::SeqCst);
            let _guard = InflightGuard(&self.inflight);
            handler(effects, caps, input).await
        })
    }

    fn inflight(&self) -> usize {
        self.inflight.load(Ordering::SeqCst)
    }
}

#[cfg(test)]
mod tests {
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::{Arc, Mutex};
    use std::task::{Context, Poll};

    use serde_json::json;

    use super::*;
    use crate::block_on;
    use crate::capability::{
        CapabilityGrant, CapabilitySet, EffectSpec, EffectTable, RollbackClass,
    };
    use crate::ids::{CapabilityId, EffectName};
    use crate::manifest::{compose, Base, Module, Slot};

    fn stack_with(module_ids: &[&str]) -> Arc<ModuleStack> {
        let slots: Vec<Slot> = module_ids
            .iter()
            .map(|id| {
                let module_id = ModuleId::new(*id).unwrap();
                Slot::new(
                    module_id.clone(),
                    Module::js(module_id, "mock-source"),
                    json!(null),
                    json!(null),
                    vec![],
                    100,
                )
                .unwrap()
            })
            .collect();
        let base = Base::new(slots).unwrap();
        Arc::new(compose(&base, &[]).unwrap())
    }

    fn echo_capabilities() -> CapabilitySet {
        CapabilitySet::empty()
            .with_capability(CapabilityId::new("echo-cap").unwrap())
            .with_grant(CapabilityGrant::new(
                EffectName::new("echo").unwrap(),
                json!({"prefix": "hi"}),
            ))
    }

    fn echo_effects_table() -> EffectTable {
        let table = EffectTable::new(100);
        table
            .register(
                EffectSpec::new(
                    EffectName::new("echo").unwrap(),
                    CapabilityId::new("echo-cap").unwrap(),
                    json!(null),
                    json!(null),
                    RollbackClass::Idempotent,
                ),
                Arc::new(|input: Value| Ok(input)),
            )
            .unwrap();
        table
    }

    /// One-shot async gate for tests: `wait()` pends until `open()`.
    #[derive(Clone, Default)]
    struct Gate {
        state: Arc<Mutex<(bool, Vec<std::task::Waker>)>>,
    }

    impl Gate {
        fn wait(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
            let gate = self.clone();
            Box::pin(async move {
                std::future::poll_fn(|cx| {
                    let mut state = gate.state.lock().unwrap();
                    if state.0 {
                        Poll::Ready(())
                    } else {
                        state.1.push(cx.waker().clone());
                        Poll::Pending
                    }
                })
                .await
            })
        }

        fn open(&self) {
            let mut state = self.state.lock().unwrap();
            state.0 = true;
            for waker in state.1.drain(..) {
                waker.wake();
            }
        }

        fn is_open(&self) -> bool {
            self.state.lock().unwrap().0
        }
    }

    fn poll_once<F: Future>(future: &mut Pin<Box<F>>) {
        let waker = std::task::Waker::noop();
        assert!(
            matches!(
                future.as_mut().poll(&mut Context::from_waker(waker)),
                Poll::Pending
            ),
            "expected the future to pend"
        );
    }

    #[test]
    fn outside_world_reachable_only_via_injected_effects() -> Result<()> {
        block_on(async {
            let main = ModuleId::new("main").unwrap();
            let isolate = MockIsolate::new(echo_capabilities());

            // Granted effect: the closure's result flows through the table.
            let echo = EffectName::new("echo").unwrap();
            let constraint = json!({"prefix": "hi"});
            isolate.register_async(main.clone(), move |effects, caps, input| {
                let echo = echo.clone();
                let constraint = constraint.clone();
                async move { effects.call(&caps, &echo, &constraint, input).await }
            });
            let generation = isolate
                .load(
                    stack_with(&["main"]),
                    echo_effects_table(),
                    ResourceLimits::default(),
                )
                .await?;
            assert_eq!(
                generation.invoke(&main, json!({"x": 1})).await?,
                json!({"x": 1})
            );

            // Ungranted effect: same closure shape, denied by the table.
            let secret_isolate = MockIsolate::new(echo_capabilities());
            let secret = EffectName::new("secret").unwrap();
            secret_isolate.register_async(main.clone(), move |effects, caps, input| {
                let secret = secret.clone();
                async move { effects.call(&caps, &secret, &json!(null), input).await }
            });
            let secret_generation = secret_isolate
                .load(
                    stack_with(&["main"]),
                    echo_effects_table(),
                    ResourceLimits::default(),
                )
                .await?;
            assert!(matches!(
                secret_generation.invoke(&main, json!(null)).await,
                Err(Error::UnknownEffect(_))
            ));
            Ok(())
        })
    }

    #[test]
    fn capability_denied_inside_mock_module() -> Result<()> {
        block_on(async {
            let main = ModuleId::new("main").unwrap();
            // Registered effect, but the mock's CapabilitySet lacks its capability.
            let isolate = MockIsolate::new(CapabilitySet::empty());
            let echo = EffectName::new("echo").unwrap();
            isolate.register_async(main.clone(), move |effects, caps, input| {
                let echo = echo.clone();
                async move {
                    effects
                        .call(&caps, &echo, &json!({"prefix": "hi"}), input)
                        .await
                }
            });
            let generation = isolate
                .load(
                    stack_with(&["main"]),
                    echo_effects_table(),
                    ResourceLimits::default(),
                )
                .await?;
            assert!(matches!(
                generation.invoke(&main, json!(1)).await,
                Err(Error::CapabilityDenied { .. })
            ));
            Ok(())
        })
    }

    #[test]
    fn generation_held_by_inflight_call_keeps_working_after_new_load() -> Result<()> {
        block_on(async {
            let main = ModuleId::new("main").unwrap();
            let isolate = MockIsolate::new(CapabilitySet::empty());
            let entered = Gate::default();
            let release = Gate::default();
            let entered_handler = entered.clone();
            let release_handler = release.clone();
            isolate.register_async(main.clone(), move |_, _, _input| {
                let entered = entered_handler.clone();
                let release = release_handler.clone();
                async move {
                    entered.open();
                    release.wait().await;
                    Ok(json!("v1"))
                }
            });

            let gen1 = isolate
                .load(
                    stack_with(&["main"]),
                    EffectTable::new(100),
                    ResourceLimits::default(),
                )
                .await?;
            let mut inflight_call = Box::pin(gen1.invoke(&main, json!(null)));
            poll_once(&mut inflight_call);
            assert!(entered.is_open());
            assert_eq!(gen1.inflight(), 1);

            // v2 behavior registered and loaded while v1 is in flight.
            isolate.register(main.clone(), |_, _, _input| Ok(json!("v2")));
            let gen2 = isolate
                .load(
                    stack_with(&["main"]),
                    EffectTable::new(100),
                    ResourceLimits::default(),
                )
                .await?;
            assert_ne!(gen1.id(), gen2.id());

            release.open();
            assert_eq!(block_on(inflight_call)?, json!("v1"));
            assert_eq!(gen1.inflight(), 0);
            assert_eq!(gen2.invoke(&main, json!(null)).await?, json!("v2"));
            Ok(())
        })
    }

    #[test]
    fn failing_load_returns_err_and_existing_generation_is_untouched() -> Result<()> {
        block_on(async {
            let main = ModuleId::new("main").unwrap();
            let isolate = MockIsolate::new(CapabilitySet::empty());
            isolate.register(main.clone(), |_, _, input| Ok(json!({"echo": input})));

            let gen1 = isolate
                .load(
                    stack_with(&["main"]),
                    EffectTable::new(100),
                    ResourceLimits::default(),
                )
                .await?;
            let gen1_id = gen1.id();
            assert_eq!(gen1.invoke(&main, json!(1)).await?, json!({"echo": 1}));

            // Stack mentions a module with no registered handler: load fails.
            let result = isolate
                .load(
                    stack_with(&["main", "ghost"]),
                    EffectTable::new(100),
                    ResourceLimits::default(),
                )
                .await;
            assert!(matches!(result, Err(Error::LoadFailed(_))));

            // Existing generation untouched: same id, still serving.
            assert_eq!(gen1.id(), gen1_id);
            assert_eq!(gen1.invoke(&main, json!(2)).await?, json!({"echo": 2}));
            Ok(())
        })
    }
}
