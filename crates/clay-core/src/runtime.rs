//! The `Runtime` facade (2.4): the only path from a submitted overlay
//! to running code — `submit` (admission) → `activate` (transactional
//! hot-swap) → `invoke`, and `drop` back to previous definitions.
//!
//! Invariants: admission before activation (I3) — `activate` accepts
//! only an [`AdmittedOverlay`] minted by [`admit`] for this runtime's
//! base; overlays are layered and named, and dropping one restores
//! previous definitions without undoing external effects (I4, I5).
//!
//! Concurrency: all methods take `&self` and are `async`. No
//! `std::sync` lock guard is ever held across an `.await`:
//! `invoke` clones the current `Arc<dyn Generation>` under a brief
//! read lock (released before the call) and runs on the generation it
//! pinned, even if a swap happens underneath it — which also makes
//! re-entrant `invoke` from an effect handler deadlock-free.
//! `activate`/`drop` use optimistic commits: snapshot the active
//! stack under a brief lock, recompose + load without holding it,
//! then re-lock and commit only if the snapshot is still current
//! (otherwise retry on the new snapshot). A swap therefore either
//! fully succeeds (new generation serving) or leaves the previous
//! generation untouched, with the same serialization at commit.
//!
//! Inspection (A4): [`Runtime::inspect`] returns a deterministic
//! [`RuntimeSnapshot`] of the serving generation — base identity and
//! digest, active overlays in activation order, every slot (base
//! slots and overlay-declared sub-slots) with its layer chain, and a
//! bounded history ([`MAX_ADMISSION_HISTORY`]) of recent `submit`
//! admissions, admitted and rejected alike. The snapshot is
//! `Serialize` with sorted maps/vectors and canonicalized JSON
//! values, so [`Runtime::inspect_json`] is byte-stable for two
//! runtimes driven through identical histories. History entries are
//! stored with their `AdmittedOverlay` token stripped: inspection
//! must never hand out a usable activation token.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, RwLock, RwLockReadGuard, RwLockWriteGuard};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::admission::{
    admit_with_active, effective_layer_capabilities, AdmissionReport, AdmittedOverlay,
};
use crate::capability::{CapabilityGrant, CapabilitySet, EffectTable};
use crate::error::{Error, Result};
use crate::ids::{BaseDigest, GenerationId, ModuleId, OverlayName, Version};
use crate::isolate::{Generation, Isolate, ResourceLimits};
use crate::manifest::{compose, Base, LayerKind, ModuleStack, Overlay, OverlayTarget};
use crate::schema::SlotSchemaSet;
use crate::{Compatibility, ContractSuite};

/// Maximum number of `submit` admissions kept in the inspection
/// history (A4). Oldest entries are dropped first.
pub const MAX_ADMISSION_HISTORY: usize = 64;

/// One active overlay, as reported by [`Runtime::inspect`]: its
/// name, version, and target, in activation order.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OverlayRef {
    #[serde(default)]
    pub package_digest: String,
    #[serde(default)]
    pub compatibility: Option<Compatibility>,
    pub name: OverlayName,
    pub version: Version,
    pub target: OverlayTarget,
}

impl OverlayRef {
    /// The slot this overlay targets.
    pub fn slot(&self) -> &ModuleId {
        self.target.slot()
    }

    pub fn is_replaces(&self) -> bool {
        self.target.is_replaces()
    }

    pub fn is_extends(&self) -> bool {
        self.target.is_extends()
    }
}

/// One layer of a slot's chain, as reported by [`Runtime::inspect`]:
/// how the layer sits in the chain, its internal VM name, its
/// origin (the overlay that shipped it; `None` for the base layer),
/// and its own effective grants and budget.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LayerSnapshot {
    pub kind: LayerKind,
    pub vm_name: String,
    /// Origin overlay of this layer; `None` for the base layer.
    pub overlay: Option<OverlayName>,
    pub version: Option<Version>,
    pub effective_grants: Vec<CapabilityGrant>,
    pub budget: usize,
}

impl LayerSnapshot {
    /// Origin overlay of this layer (alias for the `overlay` field).
    pub fn origin(&self) -> Option<&OverlayName> {
        self.overlay.as_ref()
    }
}

/// One slot in the serving stack, as reported by
/// [`Runtime::inspect`]: a base slot, or a sub-slot declared by an
/// active overlay (`declared_by` / `parent_slot` set there).
/// `effective_grants` and `budget` describe the head (topmost)
/// layer; every layer's own values are in `layers`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SlotSnapshot {
    #[serde(default)]
    pub contract_version: Option<Version>,
    pub id: ModuleId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_slot: Option<ModuleId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub declared_by: Option<OverlayName>,
    pub input_schema: Value,
    pub output_schema: Value,
    /// Ceiling grants of the slot, sorted.
    pub grants: Vec<CapabilityGrant>,
    pub budget_ceiling: usize,
    /// Effective grants of the head layer, sorted.
    pub effective_grants: Vec<CapabilityGrant>,
    /// Effective budget of the head layer.
    pub budget: usize,
    /// Layer chain, bottom (`base` / `declared`) to head.
    pub layers: Vec<LayerSnapshot>,
}

impl SlotSnapshot {
    pub fn is_declared(&self) -> bool {
        self.declared_by.is_some()
    }
}

/// Deterministic snapshot of a [`Runtime`] at one instant (A4):
/// base identity/digest, the serving generation, active overlays in
/// activation order, every slot in the serving stack, and the
/// bounded recent admission history.
///
/// `base_name` / `base_version` are the identity given to
/// [`Base::new_named`], or `None` for a base built with
/// [`Base::new`] / [`Base::empty`]. `admissions` is chronological
/// (oldest first), capped at [`MAX_ADMISSION_HISTORY`], and its
/// entries carry no `AdmittedOverlay` token (see module docs).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RuntimeSnapshot {
    pub base_name: Option<String>,
    pub base_version: Option<Version>,
    pub base_digest: BaseDigest,
    pub generation: GenerationId,
    pub active_overlays: Vec<OverlayRef>,
    pub slots: BTreeMap<ModuleId, SlotSnapshot>,
    pub admissions: Vec<AdmissionReport>,
}

/// Recursively rebuild a JSON value with object keys sorted, so
/// serialization does not depend on insertion order.
fn canonical_value(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut entries: Vec<(&String, &Value)> = map.iter().collect();
            entries.sort_by(|a, b| a.0.cmp(b.0));
            let mut sorted = serde_json::Map::new();
            for (key, member) in entries {
                sorted.insert(key.clone(), canonical_value(member));
            }
            Value::Object(sorted)
        }
        Value::Array(items) => Value::Array(items.iter().map(canonical_value).collect()),
        other => other.clone(),
    }
}

fn canonical_grant(grant: &CapabilityGrant) -> CapabilityGrant {
    CapabilityGrant::new(grant.effect.clone(), canonical_value(&grant.constraint))
}

/// Grants sorted by (effect, canonical constraint) and
/// de-duplicated, with constraints canonicalized: the snapshot form.
fn sorted_grants(grants: &[CapabilityGrant]) -> Vec<CapabilityGrant> {
    let mut sorted: Vec<CapabilityGrant> = grants.iter().map(canonical_grant).collect();
    sorted.sort_by(|a, b| {
        a.effect.cmp(&b.effect).then_with(|| {
            let left = serde_json::to_string(&a.constraint).unwrap_or_default();
            let right = serde_json::to_string(&b.constraint).unwrap_or_default();
            left.cmp(&right)
        })
    });
    sorted.dedup();
    sorted
}

/// The stored/inspected form of an admission report: token stripped
/// (inspection must not leak a usable `AdmittedOverlay`), schemas
/// and constraints canonicalized, grant lists sorted.
fn inspected_admission(report: &AdmissionReport) -> AdmissionReport {
    let mut stored = report.clone();
    stored.admitted = None;
    let manifest = &mut stored.overlay.manifest;
    manifest.input_schema = canonical_value(&manifest.input_schema);
    manifest.output_schema = canonical_value(&manifest.output_schema);
    manifest.required_capabilities = sorted_grants(&manifest.required_capabilities);
    for declared in &mut manifest.declares_slots {
        declared.input_schema = canonical_value(&declared.input_schema);
        declared.output_schema = canonical_value(&declared.output_schema);
        let mut capabilities: Vec<_> = declared.grants.capabilities().to_vec();
        capabilities.sort();
        capabilities.dedup();
        declared.grants = CapabilitySet::new(capabilities, sorted_grants(declared.grants.grants()));
    }
    stored
}

/// One serving generation pinned together with the stack it was
/// loaded from and that stack's schema validators (base slots plus
/// any declared sub-slots, A3), so an invoke validates against
/// exactly the slots its generation serves — and a dropped sub-slot
/// stops validating the moment its declaring overlay is dropped.
/// [`Runtime::inspect`] reads slots from this same stack, so a
/// snapshot can never describe a different stack than the one
/// serving.
struct CurrentGeneration {
    generation: Arc<dyn Generation>,
    stack: Arc<ModuleStack>,
    validators: Arc<SlotSchemaSet>,
}

/// Load `stack` through `isolate` with this runtime's effective
/// limits, budgets, and per-layer capability sets.
///
/// The generation-wide (host) effect-call ceiling is the smaller of
/// the registered table's budget and the caller's
/// `max_effect_calls`. Each layer's own budget (slot ceilings lowered
/// by declared overlay budgets, carried per layer/helper in the
/// stack) is enforced by the isolate backend on that layer's own
/// effect calls only, so a low-budget declared sub-slot or helper
/// never throttles unrelated slots. The table handed to the isolate
/// is a fork, so each generation starts with a fresh budget counter.
async fn load_stack(
    isolate: &dyn Isolate,
    effects: &EffectTable,
    limits: &ResourceLimits,
    stack: &ModuleStack,
) -> Result<Arc<dyn Generation>> {
    let fork_budget = effects.budget().min(limits.max_effect_calls);
    let generation_effects = effects.fork_with_budget(fork_budget);
    let layer_capabilities = effective_layer_capabilities(stack, effects);
    isolate
        .load_with_layer_capabilities(
            Arc::new(stack.clone()),
            generation_effects,
            limits.clone(),
            &layer_capabilities,
        )
        .await
}

async fn checked_load(
    isolate: &dyn Isolate,
    effects: &EffectTable,
    limits: &ResourceLimits,
    stack: &ModuleStack,
    validators: &SlotSchemaSet,
    suite: &ContractSuite,
) -> Result<Arc<dyn Generation>> {
    if let Some(fixtures) = suite.fixture_table(effects)? {
        let trial = load_stack(isolate, &fixtures, limits, stack).await?;
        suite.run(&*trial, validators).await?;
    }
    load_stack(isolate, effects, limits, stack).await
}

/// Owns one fixed base, one isolate backend, the registered effects
/// table, resource limits, and the currently serving generation.
pub struct Runtime {
    contracts: ContractSuite,
    base: Arc<Base>,
    isolate: Arc<dyn Isolate>,
    effects: EffectTable,
    limits: ResourceLimits,
    current: RwLock<CurrentGeneration>,
    active: Mutex<Vec<AdmittedOverlay>>,
    admissions: Mutex<Vec<AdmissionReport>>,
}

impl Runtime {
    /// Build a runtime over `base` and load its initial (base-only)
    /// generation. Every slot's input/output schemas are compiled up
    /// front — a malformed schema or an external `$ref` fails
    /// construction with [`Error::Schema`], as does a base that fails
    /// to load ([`Error::LoadFailed`]).
    pub async fn new(
        base: Base,
        isolate: Arc<dyn Isolate>,
        effects: EffectTable,
        limits: ResourceLimits,
    ) -> Result<Self> {
        Self::new_with_contracts(base, isolate, effects, limits, ContractSuite::default()).await
    }

    /// Verify the base and every candidate stack in a throwaway generation
    /// before loading it with real host handlers.
    pub async fn new_with_contracts(
        base: Base,
        isolate: Arc<dyn Isolate>,
        effects: EffectTable,
        limits: ResourceLimits,
        contracts: ContractSuite,
    ) -> Result<Self> {
        let base = Arc::new(base);
        let stack = Arc::new(compose(&base, &[])?);
        let validators = Arc::new(SlotSchemaSet::for_stack(&stack)?);
        let generation = checked_load(
            &*isolate,
            &effects,
            &limits,
            &stack,
            &validators,
            &contracts,
        )
        .await?;
        Ok(Self {
            contracts,
            base,
            isolate,
            effects,
            limits,
            current: RwLock::new(CurrentGeneration {
                generation,
                stack,
                validators,
            }),
            active: Mutex::new(Vec::new()),
            admissions: Mutex::new(Vec::new()),
        })
    }

    /// The fixed base this runtime serves.
    pub fn base(&self) -> &Base {
        &self.base
    }

    /// Id of the generation currently serving.
    pub fn generation_id(&self) -> GenerationId {
        self.read_current().generation.id()
    }

    /// Run admission for `overlay` (schema → capability → budget →
    /// declared tests) and return the report. Declared tests run in a
    /// throwaway generation with mock effects: a stubbed fork of the
    /// registered table (same specs, handlers return `null`), so no
    /// real effect handler runs during admission. On success the
    /// report carries the `AdmittedOverlay` to pass to [`Runtime::activate`].
    ///
    /// Every call — admitted or rejected — is recorded in the
    /// bounded admission history exposed by [`Runtime::inspect`]
    /// (cap [`MAX_ADMISSION_HISTORY`], oldest dropped), with the
    /// token stripped from the stored copy.
    pub async fn submit(&self, overlay: Overlay) -> AdmissionReport {
        let mock_effects = self.effects.mock_fork();
        // Admit against the active stack (A3): the target and any
        // declared sub-slot parents may name sub-slots declared by
        // already-active overlays.
        let active_overlays: Vec<Overlay> = {
            let active = self.lock_active();
            active
                .iter()
                .map(|overlay| overlay.overlay().clone())
                .collect()
        };
        let report = admit_with_active(
            &self.base,
            &*self.isolate,
            &mock_effects,
            &self.limits,
            overlay,
            &active_overlays,
        )
        .await;
        self.record_admission(&report);
        report
    }

    fn record_admission(&self, report: &AdmissionReport) {
        let mut admissions = self.lock_admissions();
        admissions.push(inspected_admission(report));
        let excess = admissions.len().saturating_sub(MAX_ADMISSION_HISTORY);
        if excess > 0 {
            admissions.drain(0..excess);
        }
    }

    /// Activate an admitted overlay: reject a stale base digest with
    /// [`Error::StaleAdmission`], recompose base + active overlays +
    /// this one, load a new generation, and swap it in only on success.
    /// On [`Error::LoadFailed`] (or a composition error) the previous
    /// generation keeps serving and the active stack is unchanged. The
    /// overlay is consumed either way; resubmit to re-admit.
    pub async fn activate(&self, admitted: AdmittedOverlay) -> Result<()> {
        admitted.verify_base(self.base.digest())?;
        // Optimistic commit (see module docs): load outside the lock,
        // commit under it only if the active stack is unchanged.
        loop {
            let (snapshot_stack, mut candidates) = {
                let active = self.lock_active();
                // Names can be reused for different package bytes during a load.
                let original = Arc::clone(&self.read_current().stack);
                let candidates = active
                    .iter()
                    .map(|overlay| overlay.overlay().clone())
                    .collect::<Vec<_>>();
                (original, candidates)
            };
            candidates.push(admitted.overlay().clone());
            let stack = Arc::new(compose(&self.base, &candidates)?);
            let validators = Arc::new(SlotSchemaSet::for_stack(&stack)?);
            let generation = checked_load(
                &*self.isolate,
                &self.effects,
                &self.limits,
                &stack,
                &validators,
                &self.contracts,
            )
            .await?;
            let mut active = self.lock_active();
            let mut current = self.write_current();
            if Arc::ptr_eq(&current.stack, &snapshot_stack) {
                active.push(admitted);
                *current = CurrentGeneration {
                    generation,
                    stack,
                    validators,
                };
                return Ok(());
            }
            // A concurrent activate/drop committed first: retry on
            // the new snapshot (recompose may now legitimately fail,
            // e.g. duplicate overlay name, which propagates).
        }
    }

    /// Drop the named active overlay: recompose without it, load, and
    /// swap only on success. Restores previous definitions; effects
    /// already performed are not undone (I5). Dropping a name that is
    /// not active is [`Error::OverlayNotActive`]. Dropping the overlay
    /// that declared a sub-slot removes that slot — unless a
    /// still-active overlay targets or parents from it, in which case
    /// recomposition fails and the drop is rejected with the previous
    /// generation (and active stack) untouched.
    pub async fn drop(&self, name: &OverlayName) -> Result<()> {
        loop {
            let (snapshot_stack, candidates) = {
                let active = self.lock_active();
                if !active.iter().any(|overlay| overlay.name() == name) {
                    return Err(Error::OverlayNotActive(name.clone()));
                }
                // Names can be reused for different package bytes during a load.
                let original = Arc::clone(&self.read_current().stack);
                let candidates = active
                    .iter()
                    .filter(|overlay| overlay.name() != name)
                    .map(|overlay| overlay.overlay().clone())
                    .collect::<Vec<_>>();
                (original, candidates)
            };
            let stack = Arc::new(compose(&self.base, &candidates)?);
            let validators = Arc::new(SlotSchemaSet::for_stack(&stack)?);
            let generation = checked_load(
                &*self.isolate,
                &self.effects,
                &self.limits,
                &stack,
                &validators,
                &self.contracts,
            )
            .await?;
            let mut active = self.lock_active();
            let mut current = self.write_current();
            if Arc::ptr_eq(&current.stack, &snapshot_stack) {
                active.retain(|overlay| overlay.name() != name);
                *current = CurrentGeneration {
                    generation,
                    stack,
                    validators,
                };
                return Ok(());
            }
        }
    }

    /// Names of the active overlays, in activation order (base is implicit).
    pub fn stack(&self) -> Vec<OverlayName> {
        self.lock_active()
            .iter()
            .map(|overlay| overlay.name().clone())
            .collect()
    }

    /// Deterministic snapshot of this runtime (A4): base identity
    /// (`base_name` / `base_version` from [`Base::new_named`], else
    /// `None`) and `base_digest`, the serving `generation`, active
    /// overlays in activation order, every slot of the serving stack
    /// (base slots and overlay-declared sub-slots, with parent slot,
    /// schemas, ceiling/head grants and budgets, and the full layer
    /// chain with VM names and origins), and the bounded recent
    /// admission history — admitted **and** rejected `submit` calls
    /// with their `CheckResult` reasons (tokens stripped, cap
    /// [`MAX_ADMISSION_HISTORY`], oldest dropped).
    ///
    /// The active stack and the serving stack/generation are read
    /// under the same lock order `activate`/`drop` commit with
    /// (active first, then current), so a snapshot never pairs a new
    /// overlay list with the previous generation's slots.
    pub fn inspect(&self) -> RuntimeSnapshot {
        let (active_overlays, stack, generation) = {
            let active = self.lock_active();
            let refs = active
                .iter()
                .map(|overlay| OverlayRef {
                    package_digest: overlay.overlay().package_digest(),
                    compatibility: overlay.manifest().compatibility.clone(),
                    name: overlay.name().clone(),
                    version: overlay.manifest().version.clone(),
                    target: overlay.manifest().target(),
                })
                .collect::<Vec<_>>();
            let current = self.read_current();
            (refs, Arc::clone(&current.stack), current.generation.id())
        };
        let admissions = self.lock_admissions().clone();

        let mut slots: BTreeMap<ModuleId, SlotSnapshot> = BTreeMap::new();
        for (slot_id, info) in stack.slot_infos() {
            let chain = stack.slot_chain(slot_id).unwrap_or(&[]);
            let layers: Vec<LayerSnapshot> = chain
                .iter()
                .map(|layer| LayerSnapshot {
                    kind: layer.kind,
                    vm_name: layer.vm_name(),
                    overlay: layer.overlay.clone(),
                    version: layer.version.clone(),
                    effective_grants: sorted_grants(&layer.grants),
                    budget: layer.budget,
                })
                .collect();
            let head = chain.last();
            slots.insert(
                slot_id.clone(),
                SlotSnapshot {
                    contract_version: info.contract_version.clone(),
                    id: slot_id.clone(),
                    parent_slot: info.parent_slot.clone(),
                    declared_by: info.declared_by.clone(),
                    input_schema: canonical_value(&info.input_schema),
                    output_schema: canonical_value(&info.output_schema),
                    grants: sorted_grants(&info.grants),
                    budget_ceiling: info.budget_ceiling,
                    effective_grants: match head {
                        Some(layer) => sorted_grants(&layer.grants),
                        None => sorted_grants(&info.grants),
                    },
                    budget: head.map_or(info.budget_ceiling, |layer| layer.budget),
                    layers,
                },
            );
        }

        RuntimeSnapshot {
            base_name: self.base.name().map(str::to_owned),
            base_version: self.base.version().cloned(),
            base_digest: self.base.digest().clone(),
            generation,
            active_overlays,
            slots,
            admissions,
        }
    }

    /// [`Runtime::inspect`] serialized as compact JSON. Byte-stable:
    /// struct fields serialize in declaration order, slots are a
    /// `BTreeMap`, grant vectors are sorted, and JSON values are
    /// canonicalized with sorted object keys — two runtimes driven
    /// through identical histories (same base, same submits in the
    /// same order, same activations) produce byte-identical output,
    /// as do repeated calls with no intervening change.
    pub fn inspect_json(&self) -> Result<String> {
        let snapshot = self.inspect();
        serde_json::to_string(&snapshot).map_err(|error| {
            Error::Schema(format!("failed to serialize runtime snapshot: {error}"))
        })
    }

    /// Invoke `entry` (a base slot id, or a sub-slot declared by an
    /// active overlay) on the current generation.
    ///
    /// The current generation and its slot validators are pinned for
    /// the duration of the call; `input` is validated against the
    /// slot's input schema before the isolate is entered, and the
    /// result is validated against the output schema before it is
    /// returned — a wrong-shaped result is withheld with
    /// [`Error::Schema`], and an `entry` the pinned stack does not
    /// serve (including a dropped sub-slot) is
    /// [`Error::ModuleNotFound`]. Effects already fired by the module
    /// are not undone (I5).
    pub async fn invoke(&self, entry: &ModuleId, input: Value) -> Result<Value> {
        // Pin generation + validators together, then drop the read
        // guard before awaiting: a swap (or a re-entrant invoke from
        // an effect) never blocks.
        let (generation, validators) = {
            let current = self.read_current();
            (current.generation.clone(), Arc::clone(&current.validators))
        };
        validators.validate_input(entry, &input)?;
        let output = generation.invoke(entry, input).await?;
        validators.validate_output(entry, &output)?;
        Ok(output)
    }

    fn lock_active(&self) -> MutexGuard<'_, Vec<AdmittedOverlay>> {
        self.active
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn lock_admissions(&self) -> MutexGuard<'_, Vec<AdmissionReport>> {
        self.admissions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn read_current(&self) -> RwLockReadGuard<'_, CurrentGeneration> {
        self.current
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn write_current(&self) -> RwLockWriteGuard<'_, CurrentGeneration> {
        self.current
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}
