//! Admission results and the unforgeable [`AdmittedOverlay`] (I3).
//!
//! Nothing runs without an `AdmittedOverlay`: its fields are private and
//! its only constructor is `pub(crate)`, callable solely by the admission
//! pipeline inside this crate. It carries the [`BaseDigest`] it was
//! admitted against so activation against a different base is rejected
//! with [`Error::StaleAdmission`].

use std::collections::BTreeMap;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::capability::{CapabilitySet, EffectTable};
use crate::error::{Error, Result};
use crate::ids::{BaseDigest, ModuleId, OverlayName};
use crate::isolate::{Isolate, ResourceLimits};
use crate::manifest::{compose, Base, ModuleStack, Overlay, OverlayManifest, Slot};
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

/// Effective per-layer capability sets for a composed `stack`: each
/// module's grants (slot ∩ overlay-declared, from `compose`) filtered
/// to effects registered in `effects`, with required capability ids
/// taken from the effect specs (2.2).
pub(crate) fn effective_layer_capabilities(
    stack: &ModuleStack,
    effects: &EffectTable,
) -> BTreeMap<ModuleId, CapabilitySet> {
    stack
        .layer_grants_map()
        .iter()
        .map(|(module, grants)| {
            (
                module.clone(),
                CapabilitySet::from_registered_grants(grants, effects),
            )
        })
        .collect()
}

fn schema_check(manifest: &OverlayManifest, slot: &Slot) -> std::result::Result<(), String> {
    for (label, declared, expected) in [
        ("input_schema", &manifest.input_schema, &slot.input_schema),
        (
            "output_schema",
            &manifest.output_schema,
            &slot.output_schema,
        ),
    ] {
        // Well-formed + internal references only; nothing is fetched.
        compile_schema(declared, &format!("overlay {label}")).map_err(|error| error.to_string())?;
        if declared != expected {
            return Err(format!(
                "overlay {label} does not exactly match slot '{}' {label} \
                 (declared {}, slot {})",
                slot.id,
                serde_json::to_string(declared).unwrap_or_default(),
                serde_json::to_string(expected).unwrap_or_default()
            ));
        }
    }
    Ok(())
}

fn capability_check(manifest: &OverlayManifest, slot: &Slot) -> std::result::Result<(), String> {
    for grant in &manifest.required_capabilities {
        if !slot.grants.contains(grant) {
            return Err(format!(
                "overlay requires effect '{}' with constraint {} which is not granted \
                 to slot '{}' (exact-match required)",
                grant.effect,
                serde_json::to_string(&grant.constraint).unwrap_or_default(),
                slot.id
            ));
        }
    }
    Ok(())
}

fn budget_check(manifest: &OverlayManifest, slot: &Slot) -> std::result::Result<(), String> {
    if let Some(requested) = manifest.budget {
        if requested > slot.budget_ceiling {
            return Err(format!(
                "requested budget {requested} exceeds slot '{}' budget ceiling {}",
                slot.id, slot.budget_ceiling
            ));
        }
    }
    Ok(())
}

/// Run the manifest's declared tests in a throwaway generation through
/// the normal load/invoke path. Each declared test is a module id
/// shipped in the overlay; it is invoked with `null` input and fails
/// the check if it errors or returns `false`. The generation is
/// dropped without ever becoming current.
fn run_declared_tests(
    base: &Base,
    isolate: &dyn Isolate,
    effects: &EffectTable,
    limits: &ResourceLimits,
    overlay: &Overlay,
) -> std::result::Result<(), String> {
    if overlay.manifest.tests.is_empty() {
        return Ok(());
    }
    let stack = compose(base, std::slice::from_ref(overlay))
        .map_err(|error| format!("cannot compose throwaway test stack: {error}"))?;
    let layer_capabilities = effective_layer_capabilities(&stack, effects);
    let generation = isolate
        .load_with_layer_capabilities(
            Arc::new(stack),
            effects.clone(),
            limits.clone(),
            &layer_capabilities,
        )
        .map_err(|error| format!("throwaway test generation failed to load: {error}"))?;
    for test in &overlay.manifest.tests {
        let module = ModuleId::new(test)
            .map_err(|error| format!("invalid declared test id '{test}': {error}"))?;
        match generation.invoke(&module, json!(null)) {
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
pub fn admit(
    base: &Base,
    isolate: &dyn Isolate,
    effects: &EffectTable,
    limits: &ResourceLimits,
    overlay: Overlay,
) -> AdmissionReport {
    let manifest = &overlay.manifest;

    if let Err(error) = manifest.validate() {
        return rejected(
            overlay,
            vec![CheckResult::fail(CheckKind::Schema, error.to_string())],
        );
    }
    if let Some(target) = &manifest.extends {
        let reason = format!(
            "{}: overlay '{}' extends slot '{target}'; v0.0.1 implements replaces only",
            Error::ExtendsUnsupported,
            manifest.name
        );
        return rejected(overlay, vec![CheckResult::fail(CheckKind::Schema, reason)]);
    }
    let target = manifest
        .replaces
        .clone()
        .expect("validate() guarantees exactly one of replaces/extends");
    let Some(slot) = base.slot(&target) else {
        return rejected(
            overlay,
            vec![CheckResult::fail(
                CheckKind::Schema,
                Error::MissingTarget(target).to_string(),
            )],
        );
    };

    let mut checks = Vec::with_capacity(4);
    match schema_check(manifest, slot) {
        Ok(()) => checks.push(CheckResult::pass(CheckKind::Schema)),
        Err(reason) => {
            checks.push(CheckResult::fail(CheckKind::Schema, reason));
            return rejected(overlay, checks);
        }
    }
    match capability_check(manifest, slot) {
        Ok(()) => checks.push(CheckResult::pass(CheckKind::Capability)),
        Err(reason) => {
            checks.push(CheckResult::fail(CheckKind::Capability, reason));
            return rejected(overlay, checks);
        }
    }
    match budget_check(manifest, slot) {
        Ok(()) => checks.push(CheckResult::pass(CheckKind::Budget)),
        Err(reason) => {
            checks.push(CheckResult::fail(CheckKind::Budget, reason));
            return rejected(overlay, checks);
        }
    }
    match run_declared_tests(base, isolate, effects, limits, &overlay) {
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
