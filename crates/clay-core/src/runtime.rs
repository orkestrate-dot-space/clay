//! The `Runtime` facade (2.4): the only path from a submitted overlay
//! to running code — `submit` (admission) → `activate` (transactional
//! hot-swap) → `invoke`, and `drop` back to previous definitions.
//!
//! Invariants: admission before activation (I3) — `activate` accepts
//! only an [`AdmittedOverlay`] minted by [`admit`] for this runtime's
//! base; overlays are layered and named, and dropping one restores
//! previous definitions without undoing external effects (I4, I5).
//!
//! Concurrency: all methods take `&self`. `activate`/`drop` are
//! serialized by one mutex and hold it across recompose + load, so a
//! swap either fully succeeds (new generation serving) or leaves the
//! previous generation untouched. That mutex is never held during
//! `invoke`: an invocation clones the current
//! `Arc<dyn Generation>` under a brief read lock and runs on the
//! generation it pinned, even if a swap happens underneath it.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, RwLock, RwLockReadGuard, RwLockWriteGuard};

use serde_json::Value;

use crate::admission::{admit, effective_layer_capabilities, AdmissionReport, AdmittedOverlay};
use crate::capability::EffectTable;
use crate::error::{Error, Result};
use crate::ids::{GenerationId, ModuleId, OverlayName};
use crate::isolate::{Generation, Isolate, ResourceLimits};
use crate::manifest::{compose, Base, ModuleStack, Overlay};
use crate::schema::{compile_schema, validate_value, CompiledSchema};

/// Compiled input/output validators for one base slot.
struct SlotValidators {
    input: CompiledSchema,
    output: CompiledSchema,
}

/// Load `stack` through `isolate` with this runtime's effective
/// limits, budgets, and per-layer capability sets.
///
/// The generation-wide effect-call budget is the smallest of: the
/// registered table's budget, the caller's `max_effect_calls`, and
/// every layer's effective budget in the stack (slot ceilings lowered
/// by declared overlay budgets). The table handed to the isolate is a
/// fork, so each generation starts with a fresh budget counter.
fn load_stack(
    isolate: &dyn Isolate,
    effects: &EffectTable,
    limits: &ResourceLimits,
    stack: &ModuleStack,
) -> Result<Arc<dyn Generation>> {
    let mut effective_limits = limits.clone();
    for budget in stack.layer_budgets().values() {
        effective_limits.max_effect_calls = effective_limits.max_effect_calls.min(*budget);
    }
    let fork_budget = effects.budget().min(effective_limits.max_effect_calls);
    let generation_effects = effects.fork_with_budget(fork_budget);
    let layer_capabilities = effective_layer_capabilities(stack, effects);
    isolate.load_with_layer_capabilities(
        Arc::new(stack.clone()),
        generation_effects,
        effective_limits,
        &layer_capabilities,
    )
}

/// Owns one fixed base, one isolate backend, the registered effects
/// table, resource limits, and the currently serving generation.
pub struct Runtime {
    base: Arc<Base>,
    isolate: Arc<dyn Isolate>,
    effects: EffectTable,
    limits: ResourceLimits,
    validators: HashMap<ModuleId, SlotValidators>,
    generation: RwLock<Arc<dyn Generation>>,
    active: Mutex<Vec<AdmittedOverlay>>,
}

impl Runtime {
    /// Build a runtime over `base` and load its initial (base-only)
    /// generation. Every slot's input/output schemas are compiled up
    /// front — a malformed schema or an external `$ref` fails
    /// construction with [`Error::Schema`], as does a base that fails
    /// to load ([`Error::LoadFailed`]).
    pub fn new(
        base: Base,
        isolate: Arc<dyn Isolate>,
        effects: EffectTable,
        limits: ResourceLimits,
    ) -> Result<Self> {
        let base = Arc::new(base);
        let mut validators = HashMap::new();
        for slot in base.slots().values() {
            validators.insert(
                slot.id.clone(),
                SlotValidators {
                    input: compile_schema(
                        &slot.input_schema,
                        &format!("input_schema of slot '{}'", slot.id),
                    )?,
                    output: compile_schema(
                        &slot.output_schema,
                        &format!("output_schema of slot '{}'", slot.id),
                    )?,
                },
            );
        }
        let stack = compose(&base, &[])?;
        let generation = load_stack(&*isolate, &effects, &limits, &stack)?;
        Ok(Self {
            base,
            isolate,
            effects,
            limits,
            validators,
            generation: RwLock::new(generation),
            active: Mutex::new(Vec::new()),
        })
    }

    /// The fixed base this runtime serves.
    pub fn base(&self) -> &Base {
        &self.base
    }

    /// Id of the generation currently serving.
    pub fn generation_id(&self) -> GenerationId {
        self.read_generation().id()
    }

    /// Run admission for `overlay` (schema → capability → budget →
    /// declared tests) and return the report. Declared tests run in a
    /// throwaway generation with mock effects: a stubbed fork of the
    /// registered table (same specs, handlers return `null`), so no
    /// real effect handler runs during admission. On success the
    /// report carries the `AdmittedOverlay` to pass to [`Runtime::activate`].
    pub fn submit(&self, overlay: Overlay) -> AdmissionReport {
        let mock_effects = self.effects.mock_fork();
        admit(
            &self.base,
            &*self.isolate,
            &mock_effects,
            &self.limits,
            overlay,
        )
    }

    /// Activate an admitted overlay: reject a stale base digest with
    /// [`Error::StaleAdmission`], recompose base + active overlays +
    /// this one, load a new generation, and swap it in only on success.
    /// On [`Error::LoadFailed`] (or a composition error) the previous
    /// generation keeps serving and the active stack is unchanged. The
    /// overlay is consumed either way; resubmit to re-admit.
    pub fn activate(&self, admitted: AdmittedOverlay) -> Result<()> {
        admitted.verify_base(self.base.digest())?;
        let mut active = self.lock_active();
        let mut candidates: Vec<Overlay> = active
            .iter()
            .map(|overlay| overlay.overlay().clone())
            .collect();
        candidates.push(admitted.overlay().clone());
        let stack = compose(&self.base, &candidates)?;
        let generation = load_stack(&*self.isolate, &self.effects, &self.limits, &stack)?;
        active.push(admitted);
        *self.write_generation() = generation;
        Ok(())
    }

    /// Drop the named active overlay: recompose without it, load, and
    /// swap only on success. Restores previous definitions; effects
    /// already performed are not undone (I5). Dropping a name that is
    /// not active is [`Error::OverlayNotActive`].
    pub fn drop(&self, name: &OverlayName) -> Result<()> {
        let mut active = self.lock_active();
        if !active.iter().any(|overlay| overlay.name() == name) {
            return Err(Error::OverlayNotActive(name.clone()));
        }
        let candidates: Vec<Overlay> = active
            .iter()
            .filter(|overlay| overlay.name() != name)
            .map(|overlay| overlay.overlay().clone())
            .collect();
        let stack = compose(&self.base, &candidates)?;
        let generation = load_stack(&*self.isolate, &self.effects, &self.limits, &stack)?;
        active.retain(|overlay| overlay.name() != name);
        *self.write_generation() = generation;
        Ok(())
    }

    /// Names of the active overlays, in activation order (base is implicit).
    pub fn stack(&self) -> Vec<OverlayName> {
        self.lock_active()
            .iter()
            .map(|overlay| overlay.name().clone())
            .collect()
    }

    /// Invoke `entry` (a base slot id) on the current generation.
    ///
    /// The current generation is pinned for the duration of the call;
    /// `input` is validated against the slot's input schema before the
    /// isolate is entered, and the result is validated against the
    /// output schema before it is returned — a wrong-shaped result is
    /// withheld with [`Error::Schema`]. Effects already fired by the
    /// module are not undone (I5).
    pub fn invoke(&self, entry: &ModuleId, input: Value) -> Result<Value> {
        let validators = self
            .validators
            .get(entry)
            .ok_or_else(|| Error::ModuleNotFound(entry.clone()))?;
        validate_value(
            &validators.input,
            &input,
            &format!("input for slot '{entry}'"),
        )?;
        let generation = self.read_generation().clone();
        let output = generation.invoke(entry, input)?;
        validate_value(
            &validators.output,
            &output,
            &format!("output for slot '{entry}'"),
        )?;
        Ok(output)
    }

    fn lock_active(&self) -> MutexGuard<'_, Vec<AdmittedOverlay>> {
        self.active
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn read_generation(&self) -> RwLockReadGuard<'_, Arc<dyn Generation>> {
        self.generation
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn write_generation(&self) -> RwLockWriteGuard<'_, Arc<dyn Generation>> {
        self.generation
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}
