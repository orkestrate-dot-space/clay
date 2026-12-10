//! Shared helpers for the QuickJS isolate integration suites.

#![allow(dead_code)]

use std::sync::Arc;
use std::time::Duration;

use clay_core::{
    Base, CapabilityGrant, CapabilityId, CapabilitySet, EffectName, EffectSpec, EffectTable,
    Module, ModuleId, ResourceLimits, RollbackClass, Slot,
};
use serde_json::{json, Value};

pub fn module_id(name: &str) -> ModuleId {
    ModuleId::new(name).unwrap()
}

/// Compose a stack whose slots are exactly `modules` (id, JS source).
pub fn stack(modules: &[(&str, &str)]) -> Arc<clay_core::ModuleStack> {
    let slots: Vec<Slot> = modules
        .iter()
        .map(|(id, source)| {
            let id = module_id(id);
            Slot::new(
                id.clone(),
                Module::js(id, *source),
                json!(null),
                json!(null),
                vec![],
                100,
            )
            .unwrap()
        })
        .collect();
    Arc::new(clay_core::compose(&Base::new(slots).unwrap(), &[]).unwrap())
}

/// A table with one identity `echo` effect (capability `echo-cap`).
pub fn echo_table(budget: usize) -> EffectTable {
    let table = EffectTable::new(budget);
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

/// Capability set granting `echo` (with its required capability).
pub fn echo_capabilities() -> CapabilitySet {
    grant("echo", "echo-cap", json!(null))
}

/// Capability set with one capability id and one grant for `effect`.
pub fn grant(effect: &str, capability: &str, constraint: Value) -> CapabilitySet {
    CapabilitySet::empty()
        .with_capability(CapabilityId::new(capability).unwrap())
        .with_grant(CapabilityGrant::new(
            EffectName::new(effect).unwrap(),
            constraint,
        ))
}

pub fn limits(memory_bytes: u64, wall_ms: u64, max_effect_calls: usize) -> ResourceLimits {
    ResourceLimits::new(
        memory_bytes,
        Duration::from_millis(wall_ms),
        max_effect_calls,
    )
}

pub fn default_limits() -> ResourceLimits {
    limits(64 * 1024 * 1024, 1_000, 100)
}
