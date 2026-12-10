//! `Runtime` facade tests (2.4) against `MockIsolate`: submit →
//! activate → invoke → drop, stale admission, failed load at
//! activation, runtime schema withholding (2.1), undeclared-effect
//! denial and budget enforcement (2.2), and generation pinning.
//!
//! Mock handlers are keyed by module id (there is no source-level
//! behaviour), so tests re-register the handler for `main` between
//! phases to mirror the module the stack would serve after each load.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};

use clay_core::{
    AdmissionOutcome, Base, CapabilityGrant, CapabilityId, CapabilitySet, EffectName, EffectSpec,
    EffectTable, Error, Isolate, MockIsolate, Module, ModuleId, Overlay, OverlayManifest,
    OverlayName, ResourceLimits, RollbackClass, Runtime, Slot, Version,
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
            Arc::new(|_input: Value| Ok(json!({"ran": true}))),
        )
        .unwrap();
    table
}

struct Fixture {
    mock: Arc<MockIsolate>,
    runtime: Runtime,
}

fn fixture() -> Fixture {
    let mock = Arc::new(MockIsolate::new(CapabilitySet::empty()));
    mock.register(main_id(), |_, _, _input| Ok(json!("base")));
    let isolate: Arc<dyn Isolate> = mock.clone();
    let runtime = Runtime::new(
        base("base-main"),
        isolate,
        effects_table(),
        ResourceLimits::default(),
    )
    .unwrap();
    Fixture { mock, runtime }
}

fn overlay(name: &str, grants: Vec<CapabilityGrant>, extra_modules: &[&str]) -> Overlay {
    let manifest = OverlayManifest::builder(OverlayName::new(name).unwrap(), Version::new(0, 1, 0))
        .replaces(main_id())
        .required_capabilities(grants)
        .input_schema(input_schema())
        .output_schema(output_schema())
        .build()
        .unwrap();
    let mut modules = vec![Module::js(main_id(), "overlay-main")];
    for id in extra_modules {
        modules.push(Module::js(ModuleId::new(id).unwrap(), "extra"));
    }
    Overlay::new(manifest, modules)
}

fn valid_input() -> Value {
    json!({"name": "x"})
}

#[test]
fn submit_activate_invoke_drop_round_trip() {
    let fixture = fixture();
    let main = main_id();
    assert_eq!(
        fixture.runtime.invoke(&main, valid_input()).unwrap(),
        json!("base")
    );
    assert!(fixture.runtime.stack().is_empty());

    let report = fixture
        .runtime
        .submit(overlay("main/v2", vec![echo_grant()], &[]));
    assert_eq!(
        report.outcome,
        AdmissionOutcome::Admitted,
        "checks: {:?}",
        report.checks
    );
    let admitted = report.into_admitted().expect("token minted");

    fixture
        .mock
        .register(main.clone(), |_, _, _input| Ok(json!("overlay")));
    fixture.runtime.activate(admitted).unwrap();
    assert_eq!(
        fixture.runtime.stack(),
        vec![OverlayName::new("main/v2").unwrap()]
    );
    assert_eq!(
        fixture.runtime.invoke(&main, valid_input()).unwrap(),
        json!("overlay")
    );

    fixture
        .mock
        .register(main.clone(), |_, _, _input| Ok(json!("base")));
    fixture
        .runtime
        .drop(&OverlayName::new("main/v2").unwrap())
        .unwrap();
    assert!(fixture.runtime.stack().is_empty());
    assert_eq!(
        fixture.runtime.invoke(&main, valid_input()).unwrap(),
        json!("base")
    );

    // Dropping again is an explicit error, not a silent no-op.
    assert!(matches!(
        fixture.runtime.drop(&OverlayName::new("main/v2").unwrap()),
        Err(Error::OverlayNotActive(_))
    ));
}

#[test]
fn stale_admission_is_rejected_by_the_other_runtime() {
    let fixture_a = fixture();
    let mock_b = Arc::new(MockIsolate::new(CapabilitySet::empty()));
    mock_b.register(main_id(), |_, _, _input| Ok(json!("base-b")));
    let isolate_b: Arc<dyn Isolate> = mock_b.clone();
    let runtime_b = Runtime::new(
        base("other-base-main"),
        isolate_b,
        effects_table(),
        ResourceLimits::default(),
    )
    .unwrap();
    assert_ne!(fixture_a.runtime.base().digest(), runtime_b.base().digest());

    let report = fixture_a
        .runtime
        .submit(overlay("main/v2", vec![echo_grant()], &[]));
    let admitted = report.into_admitted().expect("token minted against base A");

    let error = runtime_b.activate(admitted).unwrap_err();
    assert!(
        matches!(error, Error::StaleAdmission { .. }),
        "got {error:?}"
    );
    assert!(runtime_b.stack().is_empty());
    assert_eq!(
        runtime_b.invoke(&main_id(), valid_input()).unwrap(),
        json!("base-b")
    );
}

#[test]
fn failed_load_at_activate_leaves_previous_generation_serving() {
    let fixture = fixture();
    let main = main_id();
    let generation_before = fixture.runtime.generation_id();

    // The overlay ships a `ghost` module with no mock handler: it is
    // admitted (no declared tests) but fails to load at activation.
    let report = fixture
        .runtime
        .submit(overlay("main/broken", vec![echo_grant()], &["ghost"]));
    assert_eq!(
        report.outcome,
        AdmissionOutcome::Admitted,
        "checks: {:?}",
        report.checks
    );
    let admitted = report.into_admitted().unwrap();
    let error = fixture.runtime.activate(admitted).unwrap_err();
    assert!(matches!(error, Error::LoadFailed(_)), "got {error:?}");
    assert!(error.to_string().contains("ghost"), "got {error}");

    assert_eq!(fixture.runtime.generation_id(), generation_before);
    assert!(fixture.runtime.stack().is_empty());
    assert_eq!(
        fixture.runtime.invoke(&main, valid_input()).unwrap(),
        json!("base")
    );

    // Re-admitting after registering the missing handler works.
    fixture
        .mock
        .register(ModuleId::new("ghost").unwrap(), |_, _, _input| {
            Ok(json!("ghost"))
        });
    fixture
        .mock
        .register(main.clone(), |_, _, _input| Ok(json!("fixed")));
    let report = fixture
        .runtime
        .submit(overlay("main/broken", vec![echo_grant()], &["ghost"]));
    fixture
        .runtime
        .activate(report.into_admitted().unwrap())
        .unwrap();
    assert_eq!(
        fixture.runtime.invoke(&main, valid_input()).unwrap(),
        json!("fixed")
    );
}

#[test]
fn runtime_withholds_wrong_shaped_input_and_output() {
    let calls = Arc::new(AtomicUsize::new(0));
    let fixture = fixture_with_handler(Arc::clone(&calls));
    let main = main_id();

    // Wrong-shaped input never reaches the isolate.
    let error = fixture
        .runtime
        .invoke(&main, json!({"name": 3}))
        .unwrap_err();
    assert!(matches!(error, Error::Schema(_)), "got {error:?}");
    assert!(error.to_string().contains("input for slot"), "got {error}");
    assert_eq!(calls.load(Ordering::SeqCst), 0);

    // Valid input reaches the isolate; a wrong-shaped output is withheld.
    assert_eq!(
        fixture.runtime.invoke(&main, valid_input()).unwrap(),
        json!("base")
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    let report = fixture
        .runtime
        .submit(overlay("main/bad-output", vec![echo_grant()], &[]));
    let admitted = report
        .into_admitted()
        .expect("admitted: output shape is a runtime check");
    let bad_calls = Arc::clone(&calls);
    fixture.mock.register(main.clone(), move |_, _, _input| {
        bad_calls.fetch_add(1, Ordering::SeqCst);
        Ok(json!(42))
    });
    fixture.runtime.activate(admitted).unwrap();
    let error = fixture.runtime.invoke(&main, valid_input()).unwrap_err();
    assert!(matches!(error, Error::Schema(_)), "got {error:?}");
    assert!(error.to_string().contains("output for slot"), "got {error}");
}

/// A fixture whose serving `main` handler counts its invocations.
fn fixture_with_handler(calls: Arc<AtomicUsize>) -> Fixture {
    let mock = Arc::new(MockIsolate::new(CapabilitySet::empty()));
    mock.register(main_id(), move |_, _, _input| {
        calls.fetch_add(1, Ordering::SeqCst);
        Ok(json!("base"))
    });
    let isolate: Arc<dyn Isolate> = mock.clone();
    let runtime = Runtime::new(
        base("base-main"),
        isolate,
        effects_table(),
        ResourceLimits::default(),
    )
    .unwrap();
    Fixture { mock, runtime }
}

#[test]
fn module_calling_undeclared_effect_is_denied_at_runtime() {
    let fixture = fixture();
    let main = main_id();

    // Slot grants exec + echo; the overlay declares echo only, so its
    // layer must not be able to call exec even though the slot granted it.
    let report = fixture
        .runtime
        .submit(overlay("main/echo-only", vec![echo_grant()], &[]));
    assert_eq!(
        report.outcome,
        AdmissionOutcome::Admitted,
        "checks: {:?}",
        report.checks
    );
    let admitted = report.into_admitted().unwrap();

    let exec = EffectName::new("exec").unwrap();
    let echo = EffectName::new("echo").unwrap();
    fixture
        .mock
        .register(main.clone(), move |effects, caps, input| {
            if input["name"] == json!("ok") {
                effects.call(caps, &echo, &json!(null), input["name"].clone())?;
                Ok(json!("ok"))
            } else {
                effects.call(caps, &exec, &json!({"cmd": "echo"}), json!(null))?;
                Ok(json!("ran"))
            }
        });
    fixture.runtime.activate(admitted).unwrap();

    assert_eq!(
        fixture
            .runtime
            .invoke(&main, json!({"name": "ok"}))
            .unwrap(),
        json!("ok")
    );
    let error = fixture
        .runtime
        .invoke(&main, json!({"name": "please"}))
        .unwrap_err();
    assert!(
        matches!(error, Error::CapabilityDenied { .. }),
        "undeclared exec must be denied, got {error:?}"
    );
}

#[test]
fn generation_budget_is_enforced_at_runtime() {
    let fixture = fixture();
    let main = main_id();
    // Ceiling 10 (and table/limits 100 defaults): the 11th echo call of
    // one invocation must be denied by the generation's forked table.
    let report = fixture
        .runtime
        .submit(overlay("main/chatty", vec![echo_grant()], &[]));
    let admitted = report.into_admitted().unwrap();
    let echo = EffectName::new("echo").unwrap();
    fixture
        .mock
        .register(main.clone(), move |effects, caps, _input| {
            for _ in 0..11 {
                effects.call(caps, &echo, &json!(null), json!(null))?;
            }
            Ok(json!("done"))
        });
    fixture.runtime.activate(admitted).unwrap();
    let error = fixture.runtime.invoke(&main, valid_input()).unwrap_err();
    assert!(
        matches!(error, Error::BudgetExhausted { limit: 10 }),
        "got {error:?}"
    );
}

#[test]
fn in_flight_invoke_finishes_on_its_generation_during_swap() {
    let mock = Arc::new(MockIsolate::new(CapabilitySet::empty()));
    let (entered_tx, entered_rx) = mpsc::channel::<()>();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let release_rx = Arc::new(Mutex::new(release_rx));
    let main = main_id();
    mock.register(main.clone(), move |_, _, _input| {
        entered_tx.send(()).unwrap();
        release_rx.lock().unwrap().recv().unwrap();
        Ok(json!("v1"))
    });
    let isolate: Arc<dyn Isolate> = mock.clone();
    let runtime = Arc::new(
        Runtime::new(
            base("base-main"),
            isolate,
            effects_table(),
            ResourceLimits::default(),
        )
        .unwrap(),
    );

    // Mint the v2 token before the in-flight call starts.
    let report = runtime.submit(overlay("main/v2", vec![echo_grant()], &[]));
    let admitted = report.into_admitted().unwrap();

    let runtime_in_thread = Arc::clone(&runtime);
    let entry = main.clone();
    let call = std::thread::spawn(move || runtime_in_thread.invoke(&entry, valid_input()));

    entered_rx.recv().unwrap();
    // Swap generations while v1 is in flight; invoke does not block on load.
    mock.register(main.clone(), |_, _, _input| Ok(json!("v2")));
    runtime.activate(admitted).unwrap();

    release_tx.send(()).unwrap();
    assert_eq!(call.join().unwrap().unwrap(), json!("v1"));
    assert_eq!(runtime.invoke(&main, valid_input()).unwrap(), json!("v2"));
}
