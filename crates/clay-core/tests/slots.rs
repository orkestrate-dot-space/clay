//! A3 declared sub-slots in clay-core: manifest backward
//! compatibility, `compose` registration + later targeting, admission
//! attenuation (capability/budget/schema/missing-parent/collision),
//! and the `Runtime` lifecycle (direct invoke of a declared slot,
//! blocked drop while a dependent overlay is active, clean drop
//! removing the slot) against `MockIsolate`.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use clay_core::{
    admit, block_on, compose, AdmissionOutcome, Base, CapabilityGrant, CapabilitySet, CheckKind,
    CheckOutcome, DeclaredSlot, EffectName, EffectSpec, EffectTable, Error, Isolate, LayerKind,
    MockIsolate, Module, ModuleId, Overlay, OverlayManifest, OverlayName, ResourceLimits,
    RollbackClass, Runtime, Slot, Version,
};
use serde_json::{json, Value};

fn main_id() -> ModuleId {
    ModuleId::new("main").unwrap()
}

fn lint_id() -> ModuleId {
    ModuleId::new("lint").unwrap()
}

fn main_input_schema() -> Value {
    json!({
        "type": "object",
        "properties": {"name": {"type": "string"}},
        "required": ["name"],
        "additionalProperties": false
    })
}

fn main_output_schema() -> Value {
    json!({"type": "string"})
}

fn lint_input_schema() -> Value {
    json!({
        "type": "object",
        "properties": {"text": {"type": "string"}},
        "required": ["text"],
        "additionalProperties": false
    })
}

fn lint_output_schema() -> Value {
    json!({"type": "string"})
}

fn echo_grant() -> CapabilityGrant {
    CapabilityGrant::new(EffectName::new("echo").unwrap(), json!(null))
}

fn exec_grant() -> CapabilityGrant {
    CapabilityGrant::new(EffectName::new("exec").unwrap(), json!({"cmd": "echo"}))
}

fn grant_set(grants: Vec<CapabilityGrant>) -> CapabilitySet {
    let mut set = CapabilitySet::empty();
    for grant in grants {
        set = set.with_grant(grant);
    }
    set
}

/// Base with one `main` slot: grants {echo, exec}, budget ceiling 10.
fn base() -> Base {
    let main = main_id();
    Base::new(vec![Slot::new(
        main.clone(),
        Module::js(main, "base-main"),
        main_input_schema(),
        main_output_schema(),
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
                clay_core::CapabilityId::new("echo-cap").unwrap(),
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
                clay_core::CapabilityId::new("exec-cap").unwrap(),
                json!(null),
                json!(null),
                RollbackClass::NonRollbackable,
            ),
            Arc::new(|_input: Value| Ok(json!({"ran": true}))),
        )
        .unwrap();
    table
}

fn mock_isolate() -> MockIsolate {
    let isolate = MockIsolate::new(CapabilitySet::empty());
    isolate.register(main_id(), |_, _, _input| Ok(json!("base")));
    isolate.register(lint_id(), |_, _, _input| Ok(json!("lint-base")));
    isolate
}

/// The standard declared `lint` sub-slot: parent `main`, no grants,
/// budget 5 (under main's ceiling 10).
fn lint_declared() -> DeclaredSlot {
    DeclaredSlot::new(
        lint_id(),
        Some(main_id()),
        lint_input_schema(),
        lint_output_schema(),
        CapabilitySet::empty(),
        5,
    )
}

/// An overlay extending `main` that declares `declared` and ships
/// `extra_modules` alongside its `main` module.
fn declaring_overlay(
    name: &str,
    declared: DeclaredSlot,
    extra_modules: &[(&str, &str)],
) -> Overlay {
    let manifest = OverlayManifest::builder(OverlayName::new(name).unwrap(), Version::new(0, 1, 0))
        .extends(main_id())
        .input_schema(main_input_schema())
        .output_schema(main_output_schema())
        .declares_slot(declared)
        .build()
        .unwrap();
    let mut modules = vec![Module::js(main_id(), "overlay-main")];
    for (id, source) in extra_modules {
        modules.push(Module::js(ModuleId::new(id).unwrap(), *source));
    }
    Overlay::new(manifest, modules)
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
fn manifest_without_declares_slots_deserializes_unchanged() {
    // A pre-A3 manifest document (no `declares_slots` key) parses with
    // an empty declaration list.
    let old_style = json!({
        "name": "main/v1",
        "version": "0.1.0",
        "replaces": "main",
        "extends": null,
        "required_capabilities": [],
        "input_schema": {"type": "string"},
        "output_schema": {"type": "string"},
        "tests": []
    })
    .to_string();
    let manifest: OverlayManifest = serde_json::from_str(&old_style).unwrap();
    assert!(manifest.declares_slots.is_empty());
    assert_eq!(manifest.name, OverlayName::new("main/v1").unwrap());

    // Empty declarations serialize away (old documents stay byte-stable
    // in shape); non-empty declarations round-trip.
    let serialized = serde_json::to_string(&manifest).unwrap();
    assert!(!serialized.contains("declares_slots"), "got {serialized}");
    assert_eq!(
        serde_json::from_str::<OverlayManifest>(&serialized).unwrap(),
        manifest
    );

    let with_slot = declaring_overlay("main/declares", lint_declared(), &[("lint", "lint-src")]);
    let json_text = serde_json::to_string(&with_slot.manifest).unwrap();
    assert!(json_text.contains("declares_slots"), "got {json_text}");
    assert_eq!(
        serde_json::from_str::<OverlayManifest>(&json_text).unwrap(),
        with_slot.manifest
    );
}

#[test]
fn compose_registers_declared_slot_and_later_overlays_target_it() {
    let base = base();
    let declarer = declaring_overlay("main/add-lint", lint_declared(), &[("lint", "decl:lint")]);

    let stack = compose(&base, std::slice::from_ref(&declarer)).unwrap();
    let lint = lint_id();
    let info = stack.slot_info(&lint).expect("lint is a slot in the stack");
    assert!(info.is_declared());
    assert_eq!(
        info.declared_by,
        Some(OverlayName::new("main/add-lint").unwrap())
    );
    assert_eq!(info.parent_slot, Some(main_id()));
    assert_eq!(info.budget_ceiling, 5);
    assert!(info.grants.is_empty());
    assert_eq!(info.input_schema, lint_input_schema());
    assert!(stack.is_slot(&lint));
    // The shipped lint module is the bottom `Declared` layer of its
    // own chain — not a helper of `main`.
    let chain = stack.slot_chain(&lint).unwrap();
    assert_eq!(chain.len(), 1);
    assert_eq!(chain[0].kind, LayerKind::Declared);
    assert_eq!(chain[0].module.source, "decl:lint");
    assert_eq!(chain[0].budget, 5);
    assert!(stack.helpers().is_empty());
    assert_eq!(stack.module(&lint).unwrap().source, "decl:lint");

    // A later overlay may Replace the declared slot…
    let replacer = {
        let manifest =
            OverlayManifest::builder(OverlayName::new("lint/v2").unwrap(), Version::new(0, 1, 0))
                .replaces(lint.clone())
                .input_schema(lint_input_schema())
                .output_schema(lint_output_schema())
                .build()
                .unwrap();
        Overlay::new(manifest, vec![Module::js(lint.clone(), "v2:lint")])
    };
    let stack = compose(&base, &[declarer.clone(), replacer]).unwrap();
    let kinds: Vec<LayerKind> = stack
        .slot_chain(&lint)
        .unwrap()
        .iter()
        .map(|layer| layer.kind)
        .collect();
    assert_eq!(kinds, vec![LayerKind::Declared, LayerKind::Replaces]);
    assert_eq!(stack.module(&lint).unwrap().source, "v2:lint");

    // …or Extend it.
    let extender = {
        let manifest = OverlayManifest::builder(
            OverlayName::new("lint/wrap").unwrap(),
            Version::new(0, 1, 0),
        )
        .extends(lint.clone())
        .input_schema(lint_input_schema())
        .output_schema(lint_output_schema())
        .build()
        .unwrap();
        Overlay::new(manifest, vec![Module::js(lint.clone(), "wrap:lint")])
    };
    let stack = compose(&base, &[declarer.clone(), extender.clone()]).unwrap();
    let kinds: Vec<LayerKind> = stack
        .slot_chain(&lint)
        .unwrap()
        .iter()
        .map(|layer| layer.kind)
        .collect();
    assert_eq!(kinds, vec![LayerKind::Declared, LayerKind::Extends]);

    // Targeting the sub-slot *before* its declarer fails: declaration
    // is sequential in activation order.
    assert!(matches!(
        compose(&base, &[extender, declarer.clone()]),
        Err(Error::MissingTarget(_))
    ));

    // A second overlay declaring the same sub-slot collides.
    let second_declarer = declaring_overlay(
        "main/add-lint-again",
        lint_declared(),
        &[("lint", "decl2:lint")],
    );
    assert!(matches!(
        compose(&base, &[declarer.clone(), second_declarer]),
        Err(Error::DuplicateSlot(_))
    ));

    // Declaring an id that is a base slot collides too.
    let base_colliding = declaring_overlay(
        "main/redeclare-main",
        DeclaredSlot::new(
            main_id(),
            None,
            json!(true),
            json!(true),
            CapabilitySet::empty(),
            1,
        ),
        &[],
    );
    assert!(matches!(
        compose(&base, &[base_colliding]),
        Err(Error::DuplicateSlot(_))
    ));

    // The declaring overlay must ship the initial module.
    let moduleless = declaring_overlay("main/no-lint-module", lint_declared(), &[]);
    assert!(matches!(
        compose(&base, &[moduleless]),
        Err(Error::MissingReplacementModule { .. })
    ));
}

#[test]
fn declared_slot_can_parent_from_earlier_declaration_in_same_manifest() {
    // Sequential registration: a later entry in one manifest's
    // declares_slots may attenuate from an earlier entry.
    block_on(async {
        let base = base();
        let lint2 = DeclaredSlot::new(
            ModuleId::new("lint2").unwrap(),
            Some(lint_id()),
            lint_input_schema(),
            lint_output_schema(),
            CapabilitySet::empty(),
            3,
        );
        let manifest = OverlayManifest::builder(
            OverlayName::new("main/add-chain").unwrap(),
            Version::new(0, 1, 0),
        )
        .extends(main_id())
        .input_schema(main_input_schema())
        .output_schema(main_output_schema())
        .declares_slot(lint_declared())
        .declares_slot(lint2)
        .build()
        .unwrap();
        let overlay = Overlay::new(
            manifest,
            vec![
                Module::js(main_id(), "overlay-main"),
                Module::js(lint_id(), "lint-src"),
                Module::js(ModuleId::new("lint2").unwrap(), "lint2-src"),
            ],
        );
        let stack = compose(&base, std::slice::from_ref(&overlay)).unwrap();
        let info = stack.slot_info(&ModuleId::new("lint2").unwrap()).unwrap();
        assert_eq!(info.parent_slot, Some(lint_id()));
        assert_eq!(info.budget_ceiling, 3);

        let report = admit(
            &base,
            &mock_isolate(),
            &mock_table(),
            &ResourceLimits::default(),
            overlay,
        )
        .await;
        assert_eq!(
            report.outcome,
            AdmissionOutcome::Admitted,
            "checks: {:?}",
            report.checks
        );
    });
}

#[test]
fn admission_rejects_declared_slot_escalations() {
    block_on(async {
        let base = base();
        let isolate = mock_isolate();

        // (1) Ungranted effect requested from the parent.
        let secret = CapabilityGrant::new(EffectName::new("secret").unwrap(), json!(null));
        let declared = DeclaredSlot::new(
            lint_id(),
            Some(main_id()),
            lint_input_schema(),
            lint_output_schema(),
            grant_set(vec![secret]),
            5,
        );
        let report = admit(
            &base,
            &isolate,
            &mock_table(),
            &ResourceLimits::default(),
            declaring_overlay("main/escalate", declared, &[("lint", "lint-src")]),
        )
        .await;
        assert_eq!(report.outcome, AdmissionOutcome::Rejected);
        let reason = failed_reason(&report, CheckKind::Capability);
        assert!(reason.contains("secret"), "reason: {reason}");
        assert!(reason.contains("escalation"), "reason: {reason}");

        // (2) Same effect as a parent grant, wrong constraint.
        let wrong = CapabilityGrant::new(EffectName::new("exec").unwrap(), json!({"cmd": "rm"}));
        let declared = DeclaredSlot::new(
            lint_id(),
            Some(main_id()),
            lint_input_schema(),
            lint_output_schema(),
            grant_set(vec![wrong]),
            5,
        );
        let report = admit(
            &base,
            &isolate,
            &mock_table(),
            &ResourceLimits::default(),
            declaring_overlay(
                "main/escalate-constraint",
                declared,
                &[("lint", "lint-src")],
            ),
        )
        .await;
        assert_eq!(report.outcome, AdmissionOutcome::Rejected);
        let reason = failed_reason(&report, CheckKind::Capability);
        assert!(reason.contains("rm"), "reason: {reason}");
        assert!(reason.contains("escalation"), "reason: {reason}");

        // (3) Non-empty grants with parent_slot = None.
        let declared = DeclaredSlot::new(
            lint_id(),
            None,
            lint_input_schema(),
            lint_output_schema(),
            grant_set(vec![echo_grant()]),
            5,
        );
        let report = admit(
            &base,
            &isolate,
            &mock_table(),
            &ResourceLimits::default(),
            declaring_overlay("main/no-parent-grants", declared, &[("lint", "lint-src")]),
        )
        .await;
        assert_eq!(report.outcome, AdmissionOutcome::Rejected);
        let reason = failed_reason(&report, CheckKind::Capability);
        assert!(reason.contains("parent_slot is None"), "reason: {reason}");

        // (4) Missing parent slot.
        let declared = DeclaredSlot::new(
            lint_id(),
            Some(ModuleId::new("ghost").unwrap()),
            lint_input_schema(),
            lint_output_schema(),
            grant_set(vec![echo_grant()]),
            5,
        );
        let report = admit(
            &base,
            &isolate,
            &mock_table(),
            &ResourceLimits::default(),
            declaring_overlay("main/ghost-parent", declared, &[("lint", "lint-src")]),
        )
        .await;
        assert_eq!(report.outcome, AdmissionOutcome::Rejected);
        let reason = failed_reason(&report, CheckKind::Capability);
        assert!(reason.contains("does not exist"), "reason: {reason}");
        assert!(reason.contains("ghost"), "reason: {reason}");

        // (5) Budget above the parent ceiling (main ceiling is 10).
        let declared = DeclaredSlot::new(
            lint_id(),
            Some(main_id()),
            lint_input_schema(),
            lint_output_schema(),
            CapabilitySet::empty(),
            11,
        );
        let report = admit(
            &base,
            &isolate,
            &mock_table(),
            &ResourceLimits::default(),
            declaring_overlay("main/over-budget", declared, &[("lint", "lint-src")]),
        )
        .await;
        assert_eq!(report.outcome, AdmissionOutcome::Rejected);
        let reason = failed_reason(&report, CheckKind::Budget);
        assert!(reason.contains("budget 11"), "reason: {reason}");
        assert!(reason.contains("ceiling 10"), "reason: {reason}");

        // (6) Declared id collides with a base slot (schema check).
        let declared = DeclaredSlot::new(
            main_id(),
            None,
            json!(true),
            json!(true),
            CapabilitySet::empty(),
            1,
        );
        let report = admit(
            &base,
            &isolate,
            &mock_table(),
            &ResourceLimits::default(),
            declaring_overlay("main/collide-base", declared, &[]),
        )
        .await;
        assert_eq!(report.outcome, AdmissionOutcome::Rejected);
        let reason = failed_reason(&report, CheckKind::Schema);
        assert!(reason.contains("collides"), "reason: {reason}");

        // (7) External $ref in a declared schema (schema check, no fetch).
        let declared = DeclaredSlot::new(
            lint_id(),
            Some(main_id()),
            json!({"$ref": "https://example.com/lint.json"}),
            lint_output_schema(),
            CapabilitySet::empty(),
            5,
        );
        let report = admit(
            &base,
            &isolate,
            &mock_table(),
            &ResourceLimits::default(),
            declaring_overlay("main/external-ref", declared, &[("lint", "lint-src")]),
        )
        .await;
        assert_eq!(report.outcome, AdmissionOutcome::Rejected);
        let reason = failed_reason(&report, CheckKind::Schema);
        assert!(reason.contains("external"), "reason: {reason}");
        assert!(reason.contains("example.com"), "reason: {reason}");

        // (8) No initial module shipped for the declared slot.
        let report = admit(
            &base,
            &isolate,
            &mock_table(),
            &ResourceLimits::default(),
            declaring_overlay("main/no-module", lint_declared(), &[]),
        )
        .await;
        assert_eq!(report.outcome, AdmissionOutcome::Rejected);
        let reason = failed_reason(&report, CheckKind::Schema);
        assert!(
            reason.contains("no module for declared slot 'lint'"),
            "reason: {reason}"
        );

        // (9) Positive: an exact subset of the parent's grants within
        // the parent's budget admits.
        let audit = DeclaredSlot::new(
            ModuleId::new("audit").unwrap(),
            Some(main_id()),
            json!(true),
            json!(true),
            grant_set(vec![echo_grant()]),
            5,
        );
        let report = admit(
            &base,
            &isolate,
            &mock_table(),
            &ResourceLimits::default(),
            declaring_overlay("main/attenuated", audit, &[("audit", "audit-src")]),
        )
        .await;
        assert_eq!(
            report.outcome,
            AdmissionOutcome::Admitted,
            "checks: {:?}",
            report.checks
        );
        assert!(report.checks.iter().all(|check| check.passed()));
        assert!(report.admitted.is_some());

        // (10) Positive: a grants-empty declaration with no parent
        // admits (its declared budget is its own ceiling).
        let free = DeclaredSlot::new(
            lint_id(),
            None,
            lint_input_schema(),
            lint_output_schema(),
            CapabilitySet::empty(),
            3,
        );
        let report = admit(
            &base,
            &isolate,
            &mock_table(),
            &ResourceLimits::default(),
            declaring_overlay("main/parentless-empty", free, &[("lint", "lint-src")]),
        )
        .await;
        assert_eq!(
            report.outcome,
            AdmissionOutcome::Admitted,
            "checks: {:?}",
            report.checks
        );
    });
}

#[test]
fn runtime_declared_slot_lifecycle_and_dependency_blocked_drop() {
    block_on(async {
        let lint_calls = Arc::new(AtomicUsize::new(0));
        let mock = Arc::new(MockIsolate::new(CapabilitySet::empty()));
        mock.register(main_id(), |_, _, _input| Ok(json!("base")));
        let lint_calls_handler = Arc::clone(&lint_calls);
        mock.register(lint_id(), move |_, _, input| {
            lint_calls_handler.fetch_add(1, Ordering::SeqCst);
            Ok(json!(format!(
                "lint({})",
                input["text"].as_str().unwrap_or_default()
            )))
        });
        let isolate: Arc<dyn Isolate> = mock.clone();
        let runtime = Runtime::new(base(), isolate, mock_table(), ResourceLimits::default())
            .await
            .unwrap();
        let main = main_id();
        let lint = lint_id();

        // The declared slot does not exist before its declarer activates.
        assert!(matches!(
            runtime.invoke(&lint, json!({"text": "x"})).await,
            Err(Error::ModuleNotFound(_))
        ));

        // Declarer: extends main, declares lint (granted ∅).
        let report = runtime
            .submit(declaring_overlay(
                "main/add-lint",
                lint_declared(),
                &[("lint", "lint-src")],
            ))
            .await;
        assert_eq!(
            report.outcome,
            AdmissionOutcome::Admitted,
            "checks: {:?}",
            report.checks
        );
        mock.register(main.clone(), |_, _, _input| Ok(json!("extended-main")));
        runtime
            .activate(report.into_admitted().unwrap())
            .await
            .unwrap();
        assert_eq!(
            runtime.invoke(&main, json!({"name": "x"})).await.unwrap(),
            json!("extended-main")
        );

        // Runtime::invoke serves the declared slot directly, validated
        // against its declared schemas.
        assert_eq!(
            runtime.invoke(&lint, json!({"text": "hi"})).await.unwrap(),
            json!("lint(hi)")
        );
        assert_eq!(lint_calls.load(Ordering::SeqCst), 1);
        let error = runtime.invoke(&lint, json!({"text": 3})).await.unwrap_err();
        assert!(matches!(error, Error::Schema(_)), "got {error:?}");
        assert!(
            error.to_string().contains("input for slot 'lint'"),
            "got {error}"
        );
        // Wrong-shaped input never reached the handler.
        assert_eq!(lint_calls.load(Ordering::SeqCst), 1);

        // A second overlay extends the declared sub-slot. Admission
        // resolves its target against the active declared slot.
        let extender = {
            let manifest = OverlayManifest::builder(
                OverlayName::new("lint/wrap").unwrap(),
                Version::new(0, 1, 0),
            )
            .extends(lint.clone())
            .input_schema(lint_input_schema())
            .output_schema(lint_output_schema())
            .build()
            .unwrap();
            Overlay::new(manifest, vec![Module::js(lint.clone(), "wrap:lint")])
        };
        let report = runtime.submit(extender).await;
        assert_eq!(
            report.outcome,
            AdmissionOutcome::Admitted,
            "checks: {:?}",
            report.checks
        );
        let lint_calls_handler = Arc::clone(&lint_calls);
        mock.register(lint.clone(), move |_, _, input| {
            lint_calls_handler.fetch_add(1, Ordering::SeqCst);
            Ok(json!(format!(
                "wrap[lint({})]",
                input["text"].as_str().unwrap_or_default()
            )))
        });
        runtime
            .activate(report.into_admitted().unwrap())
            .await
            .unwrap();
        assert_eq!(
            runtime.invoke(&lint, json!({"text": "hi"})).await.unwrap(),
            json!("wrap[lint(hi)]")
        );

        // Dropping the declarer while the dependent extender is active
        // fails cleanly: recomposition cannot find `lint`, and the
        // previous generation/stack keep serving.
        let error = runtime
            .drop(&OverlayName::new("main/add-lint").unwrap())
            .await
            .unwrap_err();
        assert!(matches!(error, Error::MissingTarget(_)), "got {error:?}");
        assert_eq!(
            runtime.stack(),
            vec![
                OverlayName::new("main/add-lint").unwrap(),
                OverlayName::new("lint/wrap").unwrap()
            ]
        );
        assert_eq!(
            runtime
                .invoke(&lint, json!({"text": "still"}))
                .await
                .unwrap(),
            json!("wrap[lint(still)]")
        );

        // Drop the dependent first, then the declarer: the sub-slot is
        // removed cleanly with its declaring overlay.
        let lint_calls_handler = Arc::clone(&lint_calls);
        mock.register(lint.clone(), move |_, _, input| {
            lint_calls_handler.fetch_add(1, Ordering::SeqCst);
            Ok(json!(format!(
                "lint({})",
                input["text"].as_str().unwrap_or_default()
            )))
        });
        runtime
            .drop(&OverlayName::new("lint/wrap").unwrap())
            .await
            .unwrap();
        assert_eq!(
            runtime.invoke(&lint, json!({"text": "hi"})).await.unwrap(),
            json!("lint(hi)")
        );

        mock.register(main.clone(), |_, _, _input| Ok(json!("base")));
        runtime
            .drop(&OverlayName::new("main/add-lint").unwrap())
            .await
            .unwrap();
        assert!(runtime.stack().is_empty());
        assert_eq!(
            runtime.invoke(&main, json!({"name": "x"})).await.unwrap(),
            json!("base")
        );
        assert!(matches!(
            runtime.invoke(&lint, json!({"text": "x"})).await,
            Err(Error::ModuleNotFound(_))
        ));
    });
}
