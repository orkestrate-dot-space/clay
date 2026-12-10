//! Admission pipeline tests (2.1 schema, 2.2 capability/budget, 2.3
//! declared tests + minting) through the public `admit` API, using
//! `MockIsolate` and mock effect handlers.

use std::sync::Arc;

use clay_core::{
    admit, block_on, AdmissionOutcome, Base, BaseDigest, CapabilityGrant, CapabilityId,
    CapabilitySet, CheckKind, CheckOutcome, EffectName, EffectSpec, EffectTable, Error,
    MockIsolate, Module, ModuleId, Overlay, OverlayManifest, OverlayName, ResourceLimits,
    RollbackClass, Slot, Version,
};
use serde_json::{json, Value};

fn input_schema() -> Value {
    json!({
        "type": "object",
        "properties": {"name": {"type": "string"}},
        "required": ["name"],
        "additionalProperties": false
    })
}

fn output_schema() -> Value {
    json!({"type": "string"})
}

fn main_id() -> ModuleId {
    ModuleId::new("main").unwrap()
}

fn echo_grant() -> CapabilityGrant {
    CapabilityGrant::new(EffectName::new("echo").unwrap(), json!(null))
}

fn exec_grant() -> CapabilityGrant {
    CapabilityGrant::new(EffectName::new("exec").unwrap(), json!({"cmd": "echo"}))
}

fn base() -> Base {
    let main = main_id();
    Base::new(vec![Slot::new(
        main.clone(),
        Module::js(main, "base-main"),
        input_schema(),
        output_schema(),
        vec![echo_grant(), exec_grant()],
        10,
    )
    .unwrap()])
    .unwrap()
}

fn mock_table() -> EffectTable {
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
        .register(
            EffectSpec::new(
                EffectName::new("exec").unwrap(),
                CapabilityId::new("exec-cap").unwrap(),
                json!(null),
                json!(null),
                RollbackClass::NonRollbackable,
            ),
            Arc::new(|_input: Value| Ok(json!({"ran": true}))),
        )
        .unwrap();
    table
}

fn isolate() -> MockIsolate {
    let isolate = MockIsolate::new(CapabilitySet::empty());
    isolate.register(main_id(), |_, _, _input| Ok(json!("base")));
    isolate
}

/// An overlay replacing `main`, declaring `grants`, matching the slot
/// schemas unless overridden by the caller afterwards.
fn overlay(
    name: &str,
    grants: Vec<CapabilityGrant>,
    budget: Option<usize>,
    tests: &[&str],
    extra_modules: &[(&str, &str)],
) -> Overlay {
    let mut builder =
        OverlayManifest::builder(OverlayName::new(name).unwrap(), Version::new(0, 1, 0))
            .replaces(main_id())
            .required_capabilities(grants)
            .input_schema(input_schema())
            .output_schema(output_schema());
    if let Some(budget) = budget {
        builder = builder.budget(budget);
    }
    for test in tests {
        builder = builder.test(*test);
    }
    let mut modules = vec![Module::js(main_id(), "overlay-main")];
    for (id, source) in extra_modules {
        modules.push(Module::js(ModuleId::new(id).unwrap(), *source));
    }
    Overlay::new(builder.build().unwrap(), modules)
}

async fn admit_overlay(
    base: &Base,
    isolate: &MockIsolate,
    overlay: Overlay,
) -> clay_core::AdmissionReport {
    admit(
        base,
        isolate,
        &mock_table(),
        &ResourceLimits::default(),
        overlay,
    )
    .await
}

fn failed_reason(report: &clay_core::AdmissionReport, kind: CheckKind) -> String {
    let check = report.check(kind).expect("check ran");
    assert_eq!(
        check.outcome,
        CheckOutcome::Fail,
        "checks: {:?}",
        report.checks
    );
    check.reason.clone().expect("failure carries a reason")
}

#[test]
fn different_output_schema_is_rejected_at_admission() {
    block_on(async {
        let base = base();
        let mut overlay = overlay("main/bad-schema", vec![echo_grant()], None, &[], &[]);
        overlay.manifest.output_schema = json!({"type": "number"});

        let report = admit_overlay(&base, &isolate(), overlay).await;
        assert_eq!(report.outcome, AdmissionOutcome::Rejected);
        assert!(report.admitted.is_none());
        let reason = failed_reason(&report, CheckKind::Schema);
        assert!(reason.contains("output_schema"), "reason: {reason}");
        assert!(reason.contains("exactly match"), "reason: {reason}");
        // Short-circuit order: later checks did not run.
        assert_eq!(report.checks.len(), 1);
    });
}

#[test]
fn malformed_schema_is_rejected_at_admission() {
    block_on(async {
        let base = base();
        let mut overlay = overlay("main/malformed", vec![echo_grant()], None, &[], &[]);
        // Not a JSON Schema document at all (and not equal to the slot's).
        overlay.manifest.output_schema = json!(42);

        let report = admit_overlay(&base, &isolate(), overlay).await;
        assert_eq!(report.outcome, AdmissionOutcome::Rejected);
        let reason = failed_reason(&report, CheckKind::Schema);
        assert!(reason.contains("well-formed"), "reason: {reason}");
    });
}

#[test]
fn external_ref_is_rejected_without_any_fetch() {
    block_on(async {
        for reference in ["https://example.com/schema.json", "file:///tmp/schema.json"] {
            // The slot schema itself carries the external reference, and
            // the overlay declares exactly the same schema: only the
            // external-reference rule can reject this (nothing is fetched;
            // the validator build has no http/file retrievers at all).
            let external = json!({"$ref": reference});
            let main = main_id();
            let base = Base::new(vec![Slot::new(
                main.clone(),
                Module::js(main, "base-main"),
                input_schema(),
                external.clone(),
                vec![echo_grant()],
                10,
            )
            .unwrap()])
            .unwrap();
            let mut overlay = overlay("main/external-ref", vec![echo_grant()], None, &[], &[]);
            overlay.manifest.output_schema = external;

            let report = admit_overlay(&base, &isolate(), overlay).await;
            assert_eq!(
                report.outcome,
                AdmissionOutcome::Rejected,
                "ref {reference}"
            );
            let reason = failed_reason(&report, CheckKind::Schema);
            assert!(
                reason.contains("external"),
                "ref {reference}, reason: {reason}"
            );
            assert!(
                reason.contains(reference),
                "ref {reference}, reason: {reason}"
            );
        }
    });
}

#[test]
fn internal_ref_schema_passes_and_mints_admitted_overlay() {
    block_on(async {
        // Internal '#/$defs/...' reference, declared identically by the slot.
        let input = json!({
            "type": "object",
            "properties": {"name": {"$ref": "#/$defs/name"}},
            "required": ["name"],
            "$defs": {"name": {"type": "string"}}
        });
        let main = main_id();
        let base = Base::new(vec![Slot::new(
            main.clone(),
            Module::js(main, "base-main"),
            input.clone(),
            output_schema(),
            vec![echo_grant()],
            10,
        )
        .unwrap()])
        .unwrap();
        let mut overlay = overlay("main/internal-ref", vec![echo_grant()], Some(10), &[], &[]);
        overlay.manifest.input_schema = input;

        let report = admit_overlay(&base, &isolate(), overlay).await;
        assert_eq!(
            report.outcome,
            AdmissionOutcome::Admitted,
            "checks: {:?}",
            report.checks
        );
        assert_eq!(report.checks.len(), 4);
        assert!(report.checks.iter().all(|check| check.passed()));
        let admitted = report.admitted.expect("admitted token minted");
        assert_eq!(
            admitted.name(),
            &OverlayName::new("main/internal-ref").unwrap()
        );
        assert!(admitted.verify_base(base.digest()).is_ok());
        let stale = BaseDigest::from_hex(&"0".repeat(64)).unwrap();
        assert!(matches!(
            admitted.verify_base(&stale),
            Err(Error::StaleAdmission { .. })
        ));
    });
}

#[test]
fn ungranted_effect_and_constraint_mismatch_are_rejected() {
    block_on(async {
        let base = base();

        // Effect the slot never granted.
        let secret = CapabilityGrant::new(EffectName::new("secret").unwrap(), json!(null));
        let report = admit_overlay(
            &base,
            &isolate(),
            overlay("main/secret", vec![secret], None, &[], &[]),
        )
        .await;
        assert_eq!(report.outcome, AdmissionOutcome::Rejected);
        let reason = failed_reason(&report, CheckKind::Capability);
        assert!(reason.contains("secret"), "reason: {reason}");
        assert!(reason.contains("exact-match"), "reason: {reason}");
        assert_eq!(report.checks.len(), 2);

        // Same effect as a slot grant, but a different constraint.
        let wrong_constraint =
            CapabilityGrant::new(EffectName::new("exec").unwrap(), json!({"cmd": "rm"}));
        let report = admit_overlay(
            &base,
            &isolate(),
            overlay(
                "main/wrong-constraint",
                vec![wrong_constraint],
                None,
                &[],
                &[],
            ),
        )
        .await;
        assert_eq!(report.outcome, AdmissionOutcome::Rejected);
        let reason = failed_reason(&report, CheckKind::Capability);
        assert!(reason.contains("exec"), "reason: {reason}");
        assert!(reason.contains("rm"), "reason: {reason}");
    });
}

#[test]
fn budget_above_slot_ceiling_is_rejected() {
    block_on(async {
        let base = base();
        let report = admit_overlay(
            &base,
            &isolate(),
            overlay("main/over-budget", vec![echo_grant()], Some(11), &[], &[]),
        )
        .await;
        assert_eq!(report.outcome, AdmissionOutcome::Rejected);
        let reason = failed_reason(&report, CheckKind::Budget);
        assert!(reason.contains("budget 11"), "reason: {reason}");
        assert!(reason.contains("ceiling 10"), "reason: {reason}");
        assert_eq!(report.checks.len(), 3);
    });
}

#[test]
fn failing_declared_test_rejects_and_passing_test_admits() {
    block_on(async {
        let base = base();

        // Declared test returns false.
        let isolate = isolate();
        let test_id = ModuleId::new("test/check").unwrap();
        isolate.register(test_id.clone(), |_, _, _input| Ok(json!(false)));
        let report = admit_overlay(
            &base,
            &isolate,
            overlay(
                "main/failing-test",
                vec![echo_grant()],
                None,
                &["test/check"],
                &[("test/check", "test-source")],
            ),
        )
        .await;
        assert_eq!(report.outcome, AdmissionOutcome::Rejected);
        assert!(report.admitted.is_none());
        let reason = failed_reason(&report, CheckKind::Tests);
        assert!(reason.contains("test/check"), "reason: {reason}");
        assert_eq!(report.checks.len(), 4);

        // Declared test errors.
        isolate.register(test_id.clone(), |_, _, _input| {
            Err(Error::InvokeFailed("assertion boom".to_string()))
        });
        let report = admit_overlay(
            &base,
            &isolate,
            overlay(
                "main/erroring-test",
                vec![echo_grant()],
                None,
                &["test/check"],
                &[("test/check", "test-source")],
            ),
        )
        .await;
        assert_eq!(report.outcome, AdmissionOutcome::Rejected);
        let reason = failed_reason(&report, CheckKind::Tests);
        assert!(reason.contains("assertion boom"), "reason: {reason}");

        // Declared test passes by calling the mock echo effect through the
        // layer's effective grants.
        let echo = EffectName::new("echo").unwrap();
        isolate.register_async(test_id, move |effects, caps, _input| {
            let echo = echo.clone();
            async move {
                let value = effects
                    .call(&caps, &echo, &json!(null), json!("mocked"))
                    .await?;
                Ok(json!(value == json!("mocked")))
            }
        });
        let report = admit_overlay(
            &base,
            &isolate,
            overlay(
                "main/passing-test",
                vec![echo_grant()],
                None,
                &["test/check"],
                &[("test/check", "test-source")],
            ),
        )
        .await;
        assert_eq!(
            report.outcome,
            AdmissionOutcome::Admitted,
            "checks: {:?}",
            report.checks
        );
        assert!(report.check(CheckKind::Tests).unwrap().passed());
        assert!(report.admitted.is_some());
    });
}

#[test]
fn overlay_with_no_declared_tests_passes_the_test_check() {
    block_on(async {
        let base = base();
        let report = admit_overlay(
            &base,
            &isolate(),
            overlay("main/no-tests", vec![], None, &[], &[]),
        )
        .await;
        assert_eq!(
            report.outcome,
            AdmissionOutcome::Admitted,
            "checks: {:?}",
            report.checks
        );
        assert!(report.check(CheckKind::Tests).unwrap().passed());
    });
}

fn extending_overlay(name: &str, grants: Vec<CapabilityGrant>, source: &str) -> Overlay {
    let manifest = OverlayManifest::builder(OverlayName::new(name).unwrap(), Version::new(0, 1, 0))
        .extends(main_id())
        .required_capabilities(grants)
        .input_schema(input_schema())
        .output_schema(output_schema())
        .build()
        .unwrap();
    Overlay::new(manifest, vec![Module::js(main_id(), source)])
}

#[test]
fn extends_overlay_is_admitted_at_admission() {
    block_on(async {
        let base = base();
        let source =
            "import prev from \"clay:prev\"; export default async function main(i, e) { return prev(i); }";
        let report = admit_overlay(
            &base,
            &isolate(),
            extending_overlay("main/extends", vec![echo_grant()], source),
        )
        .await;
        assert_eq!(
            report.outcome,
            AdmissionOutcome::Admitted,
            "checks: {:?}",
            report.checks
        );
        assert!(report.admitted.is_some());

        // An extends overlay declaring an ungranted effect is still
        // rejected by the capability check.
        let secret = CapabilityGrant::new(EffectName::new("secret").unwrap(), json!(null));
        let report = admit_overlay(
            &base,
            &isolate(),
            extending_overlay("main/extends-secret", vec![secret], source),
        )
        .await;
        assert_eq!(report.outcome, AdmissionOutcome::Rejected);
        let reason = failed_reason(&report, CheckKind::Capability);
        assert!(reason.contains("secret"), "reason: {reason}");
    });
}

#[test]
fn replaces_overlay_importing_clay_prev_is_rejected_at_admission() {
    block_on(async {
        let base = base();
        let mut overlay = overlay("main/bad-prev", vec![echo_grant()], None, &[], &[]);
        overlay.modules[0].source =
            "import prev from \"clay:prev\"; export default prev;".to_string();

        let report = admit_overlay(&base, &isolate(), overlay).await;
        assert_eq!(report.outcome, AdmissionOutcome::Rejected);
        assert!(report.admitted.is_none());
        let reason = failed_reason(&report, CheckKind::Schema);
        assert!(reason.contains("clay:prev"), "reason: {reason}");
        assert_eq!(report.checks.len(), 1);
    });
}
