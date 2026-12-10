//! `MockIsolate`: a test-only [`Isolate`] backend (feature `testing`,
//! also available in this crate's own tests).
//!
//! "Guest modules" are Rust closures registered per module id. A closure
//! receives only the injected [`EffectTable`] and the host
//! [`CapabilitySet`]: the outside world is reachable exclusively through
//! capability-checked effect calls. Loading snapshots the registered
//! handlers for the stack's modules; a module with no registered handler
//! fails the load with [`Error::LoadFailed`] before any handle exists.
//! Memory/wall-time limits are not enforced by the mock; the effect-call
//! budget lives on the injected table.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};

use serde_json::Value;

use crate::capability::{CapabilitySet, EffectTable};
use crate::error::{Error, Result};
use crate::ids::{GenerationId, ModuleId};
use crate::isolate::{Generation, Isolate, ResourceLimits};
use crate::manifest::ModuleStack;

/// A mock guest module: `(effects, capabilities, input) -> output`.
pub type MockHandlerFn =
    Arc<dyn Fn(&EffectTable, &CapabilitySet, Value) -> Result<Value> + Send + Sync + 'static>;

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

    /// Register (or replace) the closure serving `module`. Already-loaded
    /// generations keep their snapshot; the replacement applies to the
    /// next `load`.
    pub fn register<F>(&self, module: ModuleId, handler: F)
    where
        F: Fn(&EffectTable, &CapabilitySet, Value) -> Result<Value> + Send + Sync + 'static,
    {
        self.handlers
            .write()
            .expect("mock handler lock poisoned")
            .insert(module, Arc::new(handler));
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
        layer_capabilities: Option<&BTreeMap<ModuleId, CapabilitySet>>,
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
        // Per-module capability sets: the constructor set for every
        // module on the plain path, the caller's per-layer sets on the
        // Runtime path (missing entries get an empty set).
        let mut capabilities: HashMap<ModuleId, CapabilitySet> = HashMap::new();
        for module_id in stack.modules().keys() {
            let caps = match layer_capabilities {
                Some(map) => map.get(module_id).cloned().unwrap_or_default(),
                None => self.capabilities.clone(),
            };
            capabilities.insert(module_id.clone(), caps);
        }
        let id = GenerationId(self.next_generation.fetch_add(1, Ordering::SeqCst) + 1);
        Ok(Arc::new(MockGeneration {
            id,
            handlers: Arc::new(handlers),
            effects,
            capabilities: Arc::new(capabilities),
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

struct MockGeneration {
    id: GenerationId,
    handlers: Arc<HashMap<ModuleId, MockHandlerFn>>,
    effects: EffectTable,
    capabilities: Arc<HashMap<ModuleId, CapabilitySet>>,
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

    fn invoke(&self, entry: &ModuleId, input: Value) -> Result<Value> {
        let handler = self
            .handlers
            .get(entry)
            .ok_or_else(|| Error::ModuleNotFound(entry.clone()))?;
        self.inflight.fetch_add(1, Ordering::SeqCst);
        let _guard = InflightGuard(&self.inflight);
        let caps = self
            .capabilities
            .get(entry)
            .expect("capabilities snapshotted for every stack module");
        handler(&self.effects, caps, input)
    }

    fn inflight(&self) -> usize {
        self.inflight.load(Ordering::SeqCst)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::sync::{Arc, Mutex};

    use serde_json::json;

    use super::*;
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

    #[test]
    fn outside_world_reachable_only_via_injected_effects() -> Result<()> {
        let main = ModuleId::new("main").unwrap();
        let isolate = MockIsolate::new(echo_capabilities());

        // Granted effect: the closure's result flows through the table.
        let echo = EffectName::new("echo").unwrap();
        let constraint = json!({"prefix": "hi"});
        isolate.register(main.clone(), move |effects, caps, input| {
            effects.call(caps, &echo, &constraint, input)
        });
        let generation = isolate.load(
            stack_with(&["main"]),
            echo_effects_table(),
            ResourceLimits::default(),
        )?;
        assert_eq!(generation.invoke(&main, json!({"x": 1}))?, json!({"x": 1}));

        // Ungranted effect: same closure shape, denied by the table.
        let secret_isolate = MockIsolate::new(echo_capabilities());
        let secret = EffectName::new("secret").unwrap();
        secret_isolate.register(main.clone(), move |effects, caps, input| {
            effects.call(caps, &secret, &json!(null), input)
        });
        let secret_generation = secret_isolate.load(
            stack_with(&["main"]),
            echo_effects_table(),
            ResourceLimits::default(),
        )?;
        assert!(matches!(
            secret_generation.invoke(&main, json!(null)),
            Err(Error::UnknownEffect(_))
        ));
        Ok(())
    }

    #[test]
    fn capability_denied_inside_mock_module() -> Result<()> {
        let main = ModuleId::new("main").unwrap();
        // Registered effect, but the mock's CapabilitySet lacks its capability.
        let isolate = MockIsolate::new(CapabilitySet::empty());
        let echo = EffectName::new("echo").unwrap();
        isolate.register(main.clone(), move |effects, caps, input| {
            effects.call(caps, &echo, &json!({"prefix": "hi"}), input)
        });
        let generation = isolate.load(
            stack_with(&["main"]),
            echo_effects_table(),
            ResourceLimits::default(),
        )?;
        assert!(matches!(
            generation.invoke(&main, json!(1)),
            Err(Error::CapabilityDenied { .. })
        ));
        Ok(())
    }

    #[test]
    fn generation_held_by_inflight_call_keeps_working_after_new_load() -> Result<()> {
        let main = ModuleId::new("main").unwrap();
        let isolate = MockIsolate::new(CapabilitySet::empty());

        let (entered_tx, entered_rx) = mpsc::channel::<()>();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let release_rx = Arc::new(Mutex::new(release_rx));
        isolate.register(main.clone(), move |_, _, _input| {
            entered_tx.send(()).unwrap();
            release_rx.lock().unwrap().recv().unwrap();
            Ok(json!("v1"))
        });

        let gen1 = isolate.load(
            stack_with(&["main"]),
            EffectTable::new(100),
            ResourceLimits::default(),
        )?;
        let gen1_in_thread = Arc::clone(&gen1);
        let entry = main.clone();
        let handle = std::thread::spawn(move || gen1_in_thread.invoke(&entry, json!(null)));

        entered_rx.recv().unwrap();
        assert_eq!(gen1.inflight(), 1);

        // v2 behavior registered and loaded while v1 is in flight.
        isolate.register(main.clone(), |_, _, _input| Ok(json!("v2")));
        let gen2 = isolate.load(
            stack_with(&["main"]),
            EffectTable::new(100),
            ResourceLimits::default(),
        )?;
        assert_ne!(gen1.id(), gen2.id());

        release_tx.send(()).unwrap();
        let v1_result = handle.join().unwrap()?;
        assert_eq!(v1_result, json!("v1"));
        assert_eq!(gen1.inflight(), 0);
        assert_eq!(gen2.invoke(&main, json!(null))?, json!("v2"));
        Ok(())
    }

    #[test]
    fn failing_load_returns_err_and_existing_generation_is_untouched() -> Result<()> {
        let main = ModuleId::new("main").unwrap();
        let isolate = MockIsolate::new(CapabilitySet::empty());
        isolate.register(main.clone(), |_, _, input| Ok(json!({"echo": input})));

        let gen1 = isolate.load(
            stack_with(&["main"]),
            EffectTable::new(100),
            ResourceLimits::default(),
        )?;
        let gen1_id = gen1.id();
        assert_eq!(gen1.invoke(&main, json!(1))?, json!({"echo": 1}));

        // Stack mentions a module with no registered handler: load fails.
        let result = isolate.load(
            stack_with(&["main", "ghost"]),
            EffectTable::new(100),
            ResourceLimits::default(),
        );
        assert!(matches!(result, Err(Error::LoadFailed(_))));

        // Existing generation untouched: same id, still serving.
        assert_eq!(gen1.id(), gen1_id);
        assert_eq!(gen1.invoke(&main, json!(2))?, json!({"echo": 2}));
        Ok(())
    }
}
