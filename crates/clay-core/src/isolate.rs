//! The [`Isolate`] backend trait and [`Generation`] handle (I1, I6).
//!
//! `load` evaluates the whole stack before returning `Ok`, so a failed
//! load never yields a handle and the previously serving generation is
//! untouched. Generations are hot-swappable: a call pins the generation
//! it started on.
//!
//! The async surface is spelled with [`BoxFuture`] (not `async fn` in
//! trait) so the traits stay dyn-compatible and clay-core gains no
//! executor dependency: backends may await host resources during load
//! and invoke (effects, instance acquisition, JS promise driving).

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;

use crate::capability::{BoxFuture, CapabilitySet, EffectTable};
use crate::error::Result;
use crate::ids::{GenerationId, ModuleId};
use crate::manifest::ModuleStack;

/// Resource limits for one loaded generation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResourceLimits {
    pub memory_bytes: u64,
    pub wall_time: Duration,
    pub max_effect_calls: usize,
}

impl ResourceLimits {
    pub fn new(memory_bytes: u64, wall_time: Duration, max_effect_calls: usize) -> Self {
        Self {
            memory_bytes,
            wall_time,
            max_effect_calls,
        }
    }
}

impl Default for ResourceLimits {
    fn default() -> Self {
        Self {
            memory_bytes: 64 * 1024 * 1024,
            wall_time: Duration::from_secs(1),
            max_effect_calls: 100,
        }
    }
}

/// An isolate backend (QuickJS, WASM, mock, …) behind one trait.
///
/// Implementations must give guest code no ambient authority: the only
/// way out is the injected [`EffectTable`].
pub trait Isolate: Send + Sync + 'static {
    /// Evaluate the whole stack and return a generation handle only on
    /// success. On failure return [`crate::Error::LoadFailed`] and
    /// produce no handle.
    fn load(
        &self,
        stack: Arc<ModuleStack>,
        effects: EffectTable,
        limits: ResourceLimits,
    ) -> BoxFuture<'_, Result<Arc<dyn Generation>>>;

    /// Load with caller-derived per-layer capability sets (the
    /// `Runtime` path, 2.2): each layer sees exactly the
    /// [`CapabilitySet`] given for it here — slot grants ∩
    /// overlay-declared grants ∩ registered effects — so a layer
    /// calling an effect its manifest did not declare is denied even
    /// when the slot granted it. Layers missing from the map get an
    /// empty set.
    ///
    /// The map is keyed by each layer's internal VM name
    /// ([`crate::SlotLayer::vm_name`] / [`crate::HelperLayer::vm_name`]),
    /// not by guest module id: several layers of one slot's chain
    /// share a guest id but never grants, and a `clay:prev` call must
    /// run the previous layer under *its* set.
    ///
    /// The default implementation ignores the map and delegates to
    /// [`Isolate::load`] (whose backends use their configured sets);
    /// backends that support per-layer sets override this method.
    fn load_with_layer_capabilities(
        &self,
        stack: Arc<ModuleStack>,
        effects: EffectTable,
        limits: ResourceLimits,
        _layer_capabilities: &BTreeMap<String, CapabilitySet>,
    ) -> BoxFuture<'_, Result<Arc<dyn Generation>>> {
        Box::pin(async move { self.load(stack, effects, limits).await })
    }
}

/// One loaded generation of a composed stack.
pub trait Generation: Send + Sync + 'static {
    fn id(&self) -> GenerationId;

    fn invoke(&self, entry: &ModuleId, input: Value) -> BoxFuture<'_, Result<Value>>;

    /// Number of invocations currently running on this generation.
    fn inflight(&self) -> usize;
}
