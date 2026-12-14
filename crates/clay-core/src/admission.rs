//! Admission results and the unforgeable [`AdmittedOverlay`] (I3).
//!
//! Nothing runs without an `AdmittedOverlay`: its fields are private and
//! its only constructor is `pub(crate)`, callable solely by the admission
//! pipeline inside this crate. It carries the [`BaseDigest`] it was
//! admitted against so activation against a different base is rejected
//! with [`Error::StaleAdmission`].

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::capability::{CapabilityGrant, CapabilitySet, EffectTable};
use crate::error::{Error, Result};
use crate::ids::{BaseDigest, ModuleId, OverlayName};
use crate::isolate::{Isolate, ResourceLimits};
use crate::manifest::{
    compose, Base, DeclaredSlot, ModuleStack, Overlay, OverlayManifest, Slot, SlotInfo,
};
use crate::schema::compile_schema;

/// Which admission check a [`CheckResult`] reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CheckKind {
    Schema,
    Capability,
    Budget,
    Tests,
}

/// Outcome of one admission check.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CheckOutcome {
    Pass,
    Fail,
}

/// Result of a single admission check.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckResult {
    pub kind: CheckKind,
    pub outcome: CheckOutcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl CheckResult {
    pub fn pass(kind: CheckKind) -> Self {
        Self {
            kind,
            outcome: CheckOutcome::Pass,
            reason: None,
        }
    }

    pub fn fail(kind: CheckKind, reason: impl Into<String>) -> Self {
        Self {
            kind,
            outcome: CheckOutcome::Fail,
            reason: Some(reason.into()),
        }
    }

    pub fn passed(&self) -> bool {
        self.outcome == CheckOutcome::Pass
    }
}

/// Overall admission outcome.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AdmissionOutcome {
    Admitted,
    Rejected,
}

/// Report returned by `submit`/`admit`: the submitted overlay echoed
/// back, the outcome, every check that ran, and — only when admitted —
/// the minted [`AdmittedOverlay`] token to pass to `Runtime::activate`.
/// The token is skipped in (de)serialization: it cannot be forged by
/// deserializing a report.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AdmissionReport {
    pub overlay: Overlay,
    pub outcome: AdmissionOutcome,
    pub checks: Vec<CheckResult>,
    #[serde(skip)]
    pub admitted: Option<AdmittedOverlay>,
}

impl AdmissionReport {
    pub fn is_admitted(&self) -> bool {
        self.outcome == AdmissionOutcome::Admitted
    }

    pub fn check(&self, kind: CheckKind) -> Option<&CheckResult> {
        self.checks.iter().find(|c| c.kind == kind)
    }

    /// Take the minted token out of an admitted report.
    pub fn into_admitted(self) -> Option<AdmittedOverlay> {
        self.admitted
    }
}

/// An overlay that passed admission against a specific base digest.
///
/// Construction is restricted to the admission pipeline: fields are
/// private and the constructor is `pub(crate)`. External code cannot
/// construct an `AdmittedOverlay`, nor activate a raw [`Overlay`].
///
/// # Construction is restricted
///
/// ```compile_fail
/// use clay_core::{AdmittedOverlay, BaseDigest, ModuleId, Overlay, OverlayManifest, OverlayName, Version};
/// use serde_json::json;
///
/// let manifest = OverlayManifest::builder(
///     OverlayName::new("test/x").unwrap(),
///     Version::new(0, 1, 0),
/// )
/// .replaces(ModuleId::new("main").unwrap())
/// .input_schema(json!(null))
/// .output_schema(json!(null))
/// .build()
/// .unwrap();
/// let overlay = Overlay::new(manifest, vec![]);
/// let digest = BaseDigest::from_hex(&"0".repeat(64)).unwrap();
/// let _admitted = AdmittedOverlay::new(overlay, digest, vec![]);
/// ```
///
/// # A raw overlay cannot be activated
///
/// ```compile_fail
/// use clay_core::{AdmittedOverlay, ModuleId, Overlay, OverlayManifest, OverlayName, Version};
/// use serde_json::json;
///
/// fn activate(_admitted: AdmittedOverlay) {}
///
/// let manifest = OverlayManifest::builder(
///     OverlayName::new("test/x").unwrap(),
///     Version::new(0, 1, 0),
/// )
/// .replaces(ModuleId::new("main").unwrap())
/// .input_schema(json!(null))
/// .output_schema(json!(null))
/// .build()
/// .unwrap();
/// let overlay = Overlay::new(manifest, vec![]);
/// activate(overlay);
/// ```
#[derive(Clone, Debug, PartialEq)]
pub struct AdmittedOverlay {
    overlay: Overlay,
    base_digest: BaseDigest,
    checks: Vec<CheckResult>,
}

impl AdmittedOverlay {
    /// Minted only by the admission pipeline (crate-private).
    pub(crate) fn new(overlay: Overlay, base_digest: BaseDigest, checks: Vec<CheckResult>) -> Self {
        Self {
            overlay,
            base_digest,
            checks,
        }
    }

    pub fn overlay(&self) -> &Overlay {
        &self.overlay
    }

    pub fn manifest(&self) -> &OverlayManifest {
        &self.overlay.manifest
    }

    pub fn name(&self) -> &OverlayName {
        &self.overlay.manifest.name
    }

    /// Digest of the base this overlay was admitted against.
    pub fn base_digest(&self) -> &BaseDigest {
        &self.base_digest
    }

    /// The checks that were run during admission.
    pub fn checks(&self) -> &[CheckResult] {
        &self.checks
    }

    /// Reject activation if `current` is not the admitted-against base.
    pub fn verify_base(&self, current: &BaseDigest) -> Result<()> {
        if &self.base_digest == current {
            Ok(())
        } else {
            Err(Error::StaleAdmission {
                admitted: self.base_digest.clone(),
                current: current.clone(),
            })
        }
    }
}

/// Effective per-layer capability sets for a composed `stack`: every
/// slot-chain layer's and every helper layer's grants (slot ∩
/// overlay-declared, from `compose`) filtered to effects registered in
/// `effects`, with required capability ids taken from the effect specs
/// (2.2), keyed by layer VM name so each layer in an extends chain
/// keeps its own set.
pub(crate) fn effective_layer_capabilities(
    stack: &ModuleStack,
    effects: &EffectTable,
) -> BTreeMap<String, CapabilitySet> {
    let mut sets: BTreeMap<String, CapabilitySet> = BTreeMap::new();
    for chain in stack.slot_chains().values() {
        for layer in chain {
            sets.insert(
                layer.vm_name(),
                CapabilitySet::from_registered_grants(&layer.grants, effects),
            );
        }
    }
    for helper in stack.helpers() {
        sets.insert(
            helper.vm_name(),
            CapabilitySet::from_registered_grants(&helper.grants, effects),
        );
    }
    sets
}

fn base_slot_info(slot: &Slot) -> SlotInfo {
    SlotInfo {
        contract_version: slot.contract_version.clone(),
        id: slot.id.clone(),
        input_schema: slot.input_schema.clone(),
        output_schema: slot.output_schema.clone(),
        grants: slot.grants.clone(),
        budget_ceiling: slot.budget_ceiling,
        parent_slot: None,
        declared_by: None,
    }
}

fn declared_slot_info(declared: &DeclaredSlot, declared_by: &OverlayName) -> SlotInfo {
    SlotInfo {
        contract_version: declared.contract_version.clone(),
        id: declared.id.clone(),
        input_schema: declared.input_schema.clone(),
        output_schema: declared.output_schema.clone(),
        grants: declared.grants.grants().to_vec(),
        budget_ceiling: declared.budget,
        parent_slot: declared.parent_slot.clone(),
        declared_by: Some(declared_by.clone()),
    }
}

/// Sub-slots declared by the currently active overlays, in activation
/// order. `Runtime::submit` passes these so an overlay targeting (or
/// parenting from) a declared sub-slot is admitted against the slot it
/// will actually compose onto; the standalone [`admit`] passes none.
fn active_declared_infos(active: &[Overlay]) -> BTreeMap<ModuleId, SlotInfo> {
    let mut infos = BTreeMap::new();
    for overlay in active {
        for declared in &overlay.manifest.declares_slots {
            infos.insert(
                declared.id.clone(),
                declared_slot_info(declared, &overlay.manifest.name),
            );
        }
    }
    infos
}

/// The slot `manifest` targets: a base slot, else a sub-slot declared
/// by an active overlay.
fn resolve_target_info(
    base: &Base,
    active_declared: &BTreeMap<ModuleId, SlotInfo>,
    target: &ModuleId,
) -> Option<SlotInfo> {
    if let Some(slot) = base.slot(target) {
        return Some(base_slot_info(slot));
    }
    active_declared.get(target).cloned()
}

/// Parent ceilings for declared sub-slots: every base slot plus every
/// active declared slot, as `(grants, budget ceiling)`. Callers insert
/// this manifest's own declarations sequentially, so a later declared
/// slot may parent from an earlier one in the same manifest.
fn parent_resolver(
    base: &Base,
    active_declared: &BTreeMap<ModuleId, SlotInfo>,
) -> BTreeMap<ModuleId, (Vec<CapabilityGrant>, usize)> {
    let mut parents: BTreeMap<ModuleId, (Vec<CapabilityGrant>, usize)> = base
        .slots()
        .values()
        .map(|slot| (slot.id.clone(), (slot.grants.clone(), slot.budget_ceiling)))
        .collect();
    for info in active_declared.values() {
        parents.insert(info.id.clone(), (info.grants.clone(), info.budget_ceiling));
    }
    parents
}

fn schema_check(
    overlay: &Overlay,
    target: &SlotInfo,
    base: &Base,
    active_declared: &BTreeMap<ModuleId, SlotInfo>,
) -> std::result::Result<(), String> {
    let manifest = &overlay.manifest;
    manifest
        .check_contracts(base, |id| {
            base.slot(id)
                .and_then(|s| s.contract_version.as_ref())
                .or_else(|| active_declared.get(id)?.contract_version.as_ref())
        })
        .map_err(|e| e.to_string())?;
    for (label, declared, expected) in [
        ("input_schema", &manifest.input_schema, &target.input_schema),
        (
            "output_schema",
            &manifest.output_schema,
            &target.output_schema,
        ),
    ] {
        // Well-formed + internal references only; nothing is fetched.
        compile_schema(declared, &format!("overlay {label}")).map_err(|error| error.to_string())?;
        if declared != expected {
            return Err(format!(
                "overlay {label} does not exactly match slot '{}' {label} \
                 (declared {}, slot {})",
                target.id,
                serde_json::to_string(declared).unwrap_or_default(),
                serde_json::to_string(expected).unwrap_or_default()
            ));
        }
    }
    // Declared sub-slots (A3): ids must be fresh, an initial module
    // must ship for each, and both schemas must compile (external
    // `$ref`s rejected without any fetch, as for the target slot).
    let mut seen: HashSet<&ModuleId> = HashSet::new();
    for declared in &manifest.declares_slots {
        if !seen.insert(&declared.id) {
            return Err(format!(
                "declared slot '{}' is declared more than once in one manifest (duplicate slot)",
                declared.id
            ));
        }
        if base.slot(&declared.id).is_some() || active_declared.contains_key(&declared.id) {
            return Err(format!(
                "declared slot '{}' collides with an existing slot (duplicate slot)",
                declared.id
            ));
        }
        if !overlay.modules.iter().any(|m| m.id == declared.id) {
            return Err(format!(
                "overlay '{}' provides no module for declared slot '{}'",
                manifest.name, declared.id
            ));
        }
        for (label, schema) in [
            ("input_schema", &declared.input_schema),
            ("output_schema", &declared.output_schema),
        ] {
            compile_schema(schema, &format!("declared slot '{}' {label}", declared.id))
                .map_err(|error| error.to_string())?;
        }
    }
    Ok(())
}

fn capability_check(
    manifest: &OverlayManifest,
    target: &SlotInfo,
    base: &Base,
    active_declared: &BTreeMap<ModuleId, SlotInfo>,
) -> std::result::Result<(), String> {
    for grant in &manifest.required_capabilities {
        if !target.grants.contains(grant) {
            return Err(format!(
                "overlay requires effect '{}' with constraint {} which is not granted \
                 to slot '{}' (exact-match required)",
                grant.effect,
                serde_json::to_string(&grant.constraint).unwrap_or_default(),
                target.id
            ));
        }
    }
    // Declared sub-slots (A3, I2 attenuation): non-empty grants require
    // an existing parent, and every grant must be an exact subset of
    // the parent's grants — any escalation is a capability failure.
    let mut parents = parent_resolver(base, active_declared);
    for declared in &manifest.declares_slots {
        match &declared.parent_slot {
            None => {
                if !declared.grants.is_empty() {
                    return Err(format!(
                        "declared slot '{}' declares grants {} but parent_slot is None: \
                         a sub-slot with grants must attenuate from a parent slot \
                         (missing/invalid parent_slot)",
                        declared.id,
                        serde_json::to_string(declared.grants.grants()).unwrap_or_default()
                    ));
                }
            }
            Some(parent_id) => {
                if parent_id == &declared.id {
                    return Err(format!(
                        "declared slot '{}' cannot be its own parent slot (invalid parent_slot)",
                        declared.id
                    ));
                }
                let Some((parent_grants, _parent_budget)) = parents.get(parent_id) else {
                    return Err(format!(
                        "declared slot '{}' parent slot '{}' does not exist \
                         (missing/invalid parent_slot)",
                        declared.id, parent_id
                    ));
                };
                for grant in declared.grants.grants() {
                    if !parent_grants.contains(grant) {
                        return Err(format!(
                            "declared slot '{}' requests effect '{}' with constraint {} \
                             which is not granted to parent slot '{}' \
                             (capability escalation, exact-match required)",
                            declared.id,
                            grant.effect,
                            serde_json::to_string(&grant.constraint).unwrap_or_default(),
                            parent_id
                        ));
                    }
                }
            }
        }
        parents.insert(
            declared.id.clone(),
            (declared.grants.grants().to_vec(), declared.budget),
        );
    }
    Ok(())
}

fn budget_check(
    manifest: &OverlayManifest,
    target: &SlotInfo,
    base: &Base,
    active_declared: &BTreeMap<ModuleId, SlotInfo>,
) -> std::result::Result<(), String> {
    if let Some(requested) = manifest.budget {
        if requested > target.budget_ceiling {
            return Err(format!(
                "requested budget {requested} exceeds slot '{}' budget ceiling {}",
                target.id, target.budget_ceiling
            ));
        }
    }
    // Declared sub-slots (A3): budget must not exceed the parent's
    // ceiling. A parentless (grants-empty) declaration sets its own
    // ceiling via its declared budget.
    let mut parents = parent_resolver(base, active_declared);
    for declared in &manifest.declares_slots {
        if let Some(parent_id) = &declared.parent_slot {
            if let Some((_grants, parent_budget)) = parents.get(parent_id) {
                if declared.budget > *parent_budget {
                    return Err(format!(
                        "declared slot '{}' budget {} exceeds parent slot '{}' budget ceiling {}",
                        declared.id, declared.budget, parent_id, parent_budget
                    ));
                }
            }
        }
        parents.insert(
            declared.id.clone(),
            (declared.grants.grants().to_vec(), declared.budget),
        );
    }
    Ok(())
}

/// Run the manifest's declared tests in a throwaway generation through
/// the normal load/invoke path. Each declared test is a module id
/// shipped in the overlay; it is invoked with `null` input and fails
/// the check if it errors or returns `false`. The generation is
/// dropped without ever becoming current.
async fn run_declared_tests(
    base: &Base,
    isolate: &dyn Isolate,
    effects: &EffectTable,
    limits: &ResourceLimits,
    overlay: &Overlay,
    active_overlays: &[Overlay],
) -> std::result::Result<(), String> {
    if overlay.manifest.tests.is_empty() {
        return Ok(());
    }
    // Compose on top of the active overlays: a test in an overlay that
    // targets (or calls) a declared sub-slot must load the stack it
    // will actually run in.
    let mut candidates: Vec<Overlay> = active_overlays.to_vec();
    candidates.push(overlay.clone());
    let stack = compose(base, &candidates)
        .map_err(|error| format!("cannot compose throwaway test stack: {error}"))?;
    let layer_capabilities = effective_layer_capabilities(&stack, effects);
    let generation = isolate
        .load_with_layer_capabilities(
            Arc::new(stack),
            effects.clone(),
            limits.clone(),
            &layer_capabilities,
        )
        .await
        .map_err(|error| format!("throwaway test generation failed to load: {error}"))?;
    for test in &overlay.manifest.tests {
        let module = ModuleId::new(test)
            .map_err(|error| format!("invalid declared test id '{test}': {error}"))?;
        match generation.invoke(&module, json!(null)).await {
            Ok(serde_json::Value::Bool(false)) => {
                return Err(format!("declared test '{test}' returned false"));
            }
            Ok(_) => {}
            Err(error) => {
                return Err(format!("declared test '{test}' failed: {error}"));
            }
        }
    }
    Ok(())
}

fn rejected(overlay: Overlay, checks: Vec<CheckResult>) -> AdmissionReport {
    AdmissionReport {
        overlay,
        outcome: AdmissionOutcome::Rejected,
        checks,
        admitted: None,
    }
}

/// The admission pipeline (2.1–2.3): schema → capability → budget →
/// declared tests. Mints an [`AdmittedOverlay`] (bound to
/// `base.digest()`) in the report only if every check passes; there is
/// no bypass flag. Checks after the first failure do not run.
///
/// `effects` serves two roles: its registered specs bound the
/// effective grants, and it is the effects table for the throwaway
/// test generation — pass a mock-effects table to run declared tests
/// against mocks (`Runtime::submit` passes a stubbed fork of its
/// registered table, so no real handler runs there).
///
/// Standalone admission resolves the target and declared sub-slot
/// parents against the base alone. An overlay that targets a sub-slot
/// declared by another overlay must go through `Runtime::submit`,
/// which admits against the active stack (`admit_with_active`).
pub async fn admit(
    base: &Base,
    isolate: &dyn Isolate,
    effects: &EffectTable,
    limits: &ResourceLimits,
    overlay: Overlay,
) -> AdmissionReport {
    admit_with_active(base, isolate, effects, limits, overlay, &[]).await
}

/// Admission against `base` plus the currently active overlays (the
/// `Runtime::submit` path): the target slot and declared sub-slot
/// parents may name base slots or sub-slots declared by active
/// overlays, checked against those slots' schemas, grants, and budget
/// ceilings exactly as for base slots.
pub(crate) async fn admit_with_active(
    base: &Base,
    isolate: &dyn Isolate,
    effects: &EffectTable,
    limits: &ResourceLimits,
    overlay: Overlay,
    active_overlays: &[Overlay],
) -> AdmissionReport {
    let manifest = &overlay.manifest;

    if let Err(error) = manifest.validate() {
        return rejected(
            overlay,
            vec![CheckResult::fail(CheckKind::Schema, error.to_string())],
        );
    }
    // `clay:prev` is only legal in an extends layer's slot module:
    // reject replaces overlays (and extends helpers) importing it at
    // admission, before any check runs against a test stack.
    if let Some(module) = crate::manifest::invalid_prev_import(&overlay) {
        let reason = Error::InvalidPrevImport { module }.to_string();
        return rejected(overlay, vec![CheckResult::fail(CheckKind::Schema, reason)]);
    }
    let target = manifest.target().slot().clone();
    let active_declared = active_declared_infos(active_overlays);
    let Some(target_info) = resolve_target_info(base, &active_declared, &target) else {
        return rejected(
            overlay,
            vec![CheckResult::fail(
                CheckKind::Schema,
                Error::MissingTarget(target).to_string(),
            )],
        );
    };

    let mut checks = Vec::with_capacity(4);
    match schema_check(&overlay, &target_info, base, &active_declared) {
        Ok(()) => checks.push(CheckResult::pass(CheckKind::Schema)),
        Err(reason) => {
            checks.push(CheckResult::fail(CheckKind::Schema, reason));
            return rejected(overlay, checks);
        }
    }
    match capability_check(manifest, &target_info, base, &active_declared) {
        Ok(()) => checks.push(CheckResult::pass(CheckKind::Capability)),
        Err(reason) => {
            checks.push(CheckResult::fail(CheckKind::Capability, reason));
            return rejected(overlay, checks);
        }
    }
    match budget_check(manifest, &target_info, base, &active_declared) {
        Ok(()) => checks.push(CheckResult::pass(CheckKind::Budget)),
        Err(reason) => {
            checks.push(CheckResult::fail(CheckKind::Budget, reason));
            return rejected(overlay, checks);
        }
    }
    match run_declared_tests(base, isolate, effects, limits, &overlay, active_overlays).await {
        Ok(()) => checks.push(CheckResult::pass(CheckKind::Tests)),
        Err(reason) => {
            checks.push(CheckResult::fail(CheckKind::Tests, reason));
            return rejected(overlay, checks);
        }
    }

    let admitted = AdmittedOverlay::new(overlay.clone(), base.digest().clone(), checks.clone());
    AdmissionReport {
        overlay,
        outcome: AdmissionOutcome::Admitted,
        checks,
        admitted: Some(admitted),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::ids::{ModuleId, OverlayName, Version};
    use crate::manifest::{Module, OverlayManifest};

    fn overlay() -> Overlay {
        let manifest =
            OverlayManifest::builder(OverlayName::new("test/x").unwrap(), Version::new(0, 1, 0))
                .replaces(ModuleId::new("main").unwrap())
                .input_schema(json!(null))
                .output_schema(json!(null))
                .build()
                .unwrap();
        Overlay::new(
            manifest,
            vec![Module::js(
                ModuleId::new("main").unwrap(),
                "export default 1",
            )],
        )
    }

    #[test]
    fn admitted_overlay_accessors_and_digest_binding() {
        let digest = BaseDigest::from_hex(&"a".repeat(64)).unwrap();
        let checks = vec![
            CheckResult::pass(CheckKind::Schema),
            CheckResult::pass(CheckKind::Capability),
            CheckResult::pass(CheckKind::Budget),
            CheckResult::pass(CheckKind::Tests),
        ];
        let admitted = AdmittedOverlay::new(overlay(), digest.clone(), checks);
        assert_eq!(admitted.name(), &OverlayName::new("test/x").unwrap());
        assert_eq!(admitted.manifest().version, Version::new(0, 1, 0));
        assert_eq!(admitted.base_digest(), &digest);
        assert_eq!(admitted.checks().len(), 4);
        assert!(admitted.verify_base(&digest).is_ok());

        let stale = BaseDigest::from_hex(&"b".repeat(64)).unwrap();
        assert!(matches!(
            admitted.verify_base(&stale),
            Err(Error::StaleAdmission { .. })
        ));
    }

    #[test]
    fn admission_report_helpers() {
        let report = AdmissionReport {
            overlay: overlay(),
            outcome: AdmissionOutcome::Rejected,
            checks: vec![
                CheckResult::pass(CheckKind::Schema),
                CheckResult::fail(CheckKind::Capability, "ungranted effect"),
            ],
            admitted: None,
        };
        assert!(!report.is_admitted());
        assert_eq!(
            report.check(CheckKind::Capability).unwrap().outcome,
            CheckOutcome::Fail
        );
        assert!(report
            .check(CheckKind::Capability)
            .unwrap()
            .reason
            .is_some());
        assert!(report.check(CheckKind::Tests).is_none());
    }
}
