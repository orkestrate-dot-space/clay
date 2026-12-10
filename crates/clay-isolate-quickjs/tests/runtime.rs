//! End-to-end `Runtime` tests on QuickJS (2.4): submit → admit →
//! activate → invoke → drop, stale admission, failed load at
//! activation, runtime schema withholding (2.1), undeclared-effect
//! denial (2.2), and declared tests at submit (2.3).

use std::sync::Arc;

use clay_core::{
    AdmissionOutcome, Base, CapabilityGrant, CapabilityId, CheckKind, EffectName, EffectSpec,
    EffectTable, Error, Isolate, Module, ModuleId, Overlay, OverlayManifest, OverlayName,
    ResourceLimits, RollbackClass, Runtime, Slot, Version,
};
use clay_isolate_quickjs::QuickJsIsolate;
use serde_json::{json, Value};

fn main_id() -> ModuleId {
    ModuleId::new("main").unwrap()
}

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

fn echo_grant() -> CapabilityGrant {
    CapabilityGrant::new(EffectName::new("echo").unwrap(), json!(null))
}

fn exec_grant() -> CapabilityGrant {
    CapabilityGrant::new(EffectName::new("exec").unwrap(), json!({"cmd": "echo"}))
}

const BASE_SOURCE: &str =
    "export default function main(input, effects) { return \"base:\" + input.name; }";

fn base(source: &str) -> Base {
    let main = main_id();
    Base::new(vec![Slot::new(
        main.clone(),
        Module::js(main, source),
        input_schema(),
        output_schema(),
        vec![echo_grant(), exec_grant()],
        10,
    )
    .unwrap()])
    .unwrap()
}

fn effects_table() -> EffectTable {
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
            Arc::new(|input: Value| Ok(json!({"ran": input}))),
        )
        .unwrap();
    table
}

fn runtime(base_source: &str) -> Runtime {
    let isolate: Arc<dyn Isolate> = Arc::new(QuickJsIsolate::new());
    Runtime::new(
        base(base_source),
        isolate,
        effects_table(),
        ResourceLimits::default(),
    )
    .unwrap()
}

fn overlay(
    name: &str,
    main_source: &str,
    grants: Vec<CapabilityGrant>,
    extra: Vec<Module>,
    tests: &[&str],
) -> Overlay {
    let mut builder =
        OverlayManifest::builder(OverlayName::new(name).unwrap(), Version::new(0, 1, 0))
            .replaces(main_id())
            .required_capabilities(grants)
            .input_schema(input_schema())
            .output_schema(output_schema());
    for test in tests {
        builder = builder.test(*test);
    }
    let mut modules = vec![Module::js(main_id(), main_source)];
    modules.extend(extra);
    Overlay::new(builder.build().unwrap(), modules)
}

fn valid_input() -> Value {
    json!({"name": "x"})
}

#[test]
fn submit_activate_invoke_drop_round_trip() {
    let runtime = runtime(BASE_SOURCE);
    let main = main_id();
    assert_eq!(
        runtime.invoke(&main, valid_input()).unwrap(),
        json!("base:x")
    );

    let report = runtime.submit(overlay(
        "main/overlay",
        "export default function main(input, effects) { return \"overlay:\" + input.name; }",
        vec![echo_grant()],
        vec![],
        &[],
    ));
    assert_eq!(
        report.outcome,
        AdmissionOutcome::Admitted,
        "checks: {:?}",
        report.checks
    );
    assert_eq!(report.checks.len(), 4);
    runtime.activate(report.into_admitted().unwrap()).unwrap();

    assert_eq!(
        runtime.stack(),
        vec![OverlayName::new("main/overlay").unwrap()]
    );
    assert_eq!(
        runtime.invoke(&main, valid_input()).unwrap(),
        json!("overlay:x")
    );

    runtime
        .drop(&OverlayName::new("main/overlay").unwrap())
        .unwrap();
    assert!(runtime.stack().is_empty());
    assert_eq!(
        runtime.invoke(&main, valid_input()).unwrap(),
        json!("base:x")
    );
}

#[test]
fn activation_against_a_different_base_is_stale() {
    let runtime_a = runtime(BASE_SOURCE);
    let runtime_b =
        runtime("export default function main(input, effects) { return \"other:\" + input.name; }");
    assert_ne!(runtime_a.base().digest(), runtime_b.base().digest());

    let report = runtime_a.submit(overlay(
        "main/overlay",
        "export default function main(input, effects) { return \"overlay:\" + input.name; }",
        vec![echo_grant()],
        vec![],
        &[],
    ));
    let admitted = report.into_admitted().unwrap();
    let error = runtime_b.activate(admitted).unwrap_err();
    assert!(
        matches!(error, Error::StaleAdmission { .. }),
        "got {error:?}"
    );
    assert!(runtime_b.stack().is_empty());
    assert_eq!(
        runtime_b.invoke(&main_id(), valid_input()).unwrap(),
        json!("other:x")
    );
}

#[test]
fn failed_load_at_activate_leaves_previous_generation_serving() {
    let runtime = runtime(BASE_SOURCE);
    let main = main_id();
    let generation_before = runtime.generation_id();

    for (label, source) in [
        (
            "syntax error",
            "export default function main(input, effects) { return \"x\";",
        ),
        (
            "unresolvable import",
            "import { x } from \"./ghost\";\nexport default function main(input, effects) { return x; }",
        ),
    ] {
        let report = runtime.submit(overlay("main/broken", source, vec![echo_grant()], vec![], &[]));
        assert_eq!(
            report.outcome,
            AdmissionOutcome::Admitted,
            "{label}: checks: {:?}",
            report.checks
        );
        let error = runtime.activate(report.into_admitted().unwrap()).unwrap_err();
        assert!(matches!(error, Error::LoadFailed(_)), "{label}: got {error:?}");

        assert_eq!(runtime.generation_id(), generation_before, "{label}");
        assert!(runtime.stack().is_empty(), "{label}");
        assert_eq!(runtime.invoke(&main, valid_input()).unwrap(), json!("base:x"), "{label}");
    }
}

#[test]
fn wrong_shaped_input_and_output_are_withheld() {
    let runtime = runtime(BASE_SOURCE);
    let main = main_id();

    let error = runtime.invoke(&main, json!({"name": 3})).unwrap_err();
    assert!(matches!(error, Error::Schema(_)), "got {error:?}");
    assert!(error.to_string().contains("input for slot"), "got {error}");

    let report = runtime.submit(overlay(
        "main/bad-output",
        "export default function main(input, effects) { return 42; }",
        vec![echo_grant()],
        vec![],
        &[],
    ));
    runtime.activate(report.into_admitted().unwrap()).unwrap();
    let error = runtime.invoke(&main, valid_input()).unwrap_err();
    assert!(matches!(error, Error::Schema(_)), "got {error:?}");
    assert!(error.to_string().contains("output for slot"), "got {error}");

    runtime
        .drop(&OverlayName::new("main/bad-output").unwrap())
        .unwrap();
    assert_eq!(
        runtime.invoke(&main, valid_input()).unwrap(),
        json!("base:x")
    );
}

#[test]
fn calling_an_effect_the_manifest_did_not_declare_is_denied() {
    let runtime = runtime(BASE_SOURCE);
    let main = main_id();

    // The slot grants exec, but this overlay declares only echo: its
    // frozen effects object must not offer exec.
    let report = runtime.submit(overlay(
        "main/echo-only",
        "export default function main(input, effects) {\
             if (input.name === \"ok\") { return \"echo:\" + effects.echo(input.name); }\
             return effects.exec({cmd: \"echo\"});\
         }",
        vec![echo_grant()],
        vec![],
        &[],
    ));
    assert_eq!(
        report.outcome,
        AdmissionOutcome::Admitted,
        "checks: {:?}",
        report.checks
    );
    runtime.activate(report.into_admitted().unwrap()).unwrap();

    assert_eq!(
        runtime.invoke(&main, json!({"name": "ok"})).unwrap(),
        json!("echo:ok")
    );
    let error = runtime.invoke(&main, json!({"name": "run"})).unwrap_err();
    assert!(matches!(error, Error::InvokeFailed(_)), "got {error:?}");
    assert!(
        error.to_string().contains("exec") || error.to_string().contains("not a function"),
        "got {error}"
    );
}

#[test]
fn declared_tests_run_at_submit() {
    let runtime = runtime(BASE_SOURCE);
    let main_source =
        "export default function main(input, effects) { return \"overlay:\" + input.name; }";
    let test_module = |expected: &str| {
        Module::js(
            ModuleId::new("test/check").unwrap(),
            format!(
                "import main from \"main\";\n\
                 export default function test(input, effects) {{\
                     return main({{name: \"t\"}}, effects) === \"{expected}\";\
                 }}"
            ),
        )
    };

    let report = runtime.submit(overlay(
        "main/with-test",
        main_source,
        vec![echo_grant()],
        vec![test_module("overlay:t")],
        &["test/check"],
    ));
    assert_eq!(
        report.outcome,
        AdmissionOutcome::Admitted,
        "checks: {:?}",
        report.checks
    );
    assert!(report.check(CheckKind::Tests).unwrap().passed());

    let report = runtime.submit(overlay(
        "main/with-failing-test",
        main_source,
        vec![echo_grant()],
        vec![test_module("nope:t")],
        &["test/check"],
    ));
    assert_eq!(report.outcome, AdmissionOutcome::Rejected);
    let check = report.check(CheckKind::Tests).unwrap();
    assert!(!check.passed());
    assert!(check.reason.as_ref().unwrap().contains("test/check"));
}
