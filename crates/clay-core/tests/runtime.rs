//! `Runtime` facade tests (2.4) against `MockIsolate`: submit →
//! activate → invoke → drop, stale admission, failed load at
//! activation, runtime schema withholding (2.1), undeclared-effect
//! denial and budget enforcement (2.2), and generation pinning.
//!
//! Mock handlers are keyed by module id (there is no source-level
//! behaviour), so tests re-register the handler for `main` between
//! phases to mirror the module the stack would serve after each load.

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};

use clay_core::{
    block_on, AdmissionOutcome, Base, CapabilityGrant, CapabilityId, CapabilitySet, CheckKind,
    CheckOutcome, DeclaredSlot, EffectName, EffectSpec, EffectTable, Error, Isolate, LayerKind,
    MockIsolate, Module, ModuleId, Overlay, OverlayManifest, OverlayName, ResourceLimits,
    RollbackClass, Runtime, RuntimeSnapshot, Slot, Version, MAX_ADMISSION_HISTORY,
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
    let runtime = block_on(Runtime::new(
        base("base-main"),
        isolate,
        effects_table(),
        ResourceLimits::default(),
    ))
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

fn extending_overlay(name: &str, grants: Vec<CapabilityGrant>) -> Overlay {
    let manifest = OverlayManifest::builder(OverlayName::new(name).unwrap(), Version::new(0, 1, 0))
        .extends(main_id())
        .required_capabilities(grants)
        .input_schema(input_schema())
        .output_schema(output_schema())
        .build()
        .unwrap();
    Overlay::new(manifest, vec![Module::js(main_id(), "extends-main")])
}

fn valid_input() -> Value {
    json!({"name": "x"})
}

#[test]
fn submit_activate_invoke_drop_round_trip() {
    block_on(async {
        let fixture = fixture();
        let main = main_id();
        assert_eq!(
            fixture.runtime.invoke(&main, valid_input()).await.unwrap(),
            json!("base")
        );
        assert!(fixture.runtime.stack().is_empty());

        let report = fixture
            .runtime
            .submit(overlay("main/v2", vec![echo_grant()], &[]))
            .await;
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
        fixture.runtime.activate(admitted).await.unwrap();
        assert_eq!(
            fixture.runtime.stack(),
            vec![OverlayName::new("main/v2").unwrap()]
        );
        assert_eq!(
            fixture.runtime.invoke(&main, valid_input()).await.unwrap(),
            json!("overlay")
        );

        fixture
            .mock
            .register(main.clone(), |_, _, _input| Ok(json!("base")));
        fixture
            .runtime
            .drop(&OverlayName::new("main/v2").unwrap())
            .await
            .unwrap();
        assert!(fixture.runtime.stack().is_empty());
        assert_eq!(
            fixture.runtime.invoke(&main, valid_input()).await.unwrap(),
            json!("base")
        );

        // Dropping again is an explicit error, not a silent no-op.
        assert!(matches!(
            fixture
                .runtime
                .drop(&OverlayName::new("main/v2").unwrap())
                .await,
            Err(Error::OverlayNotActive(_))
        ));
    });
}

#[test]
fn stale_admission_is_rejected_by_the_other_runtime() {
    block_on(async {
        let fixture_a = fixture();
        let mock_b = Arc::new(MockIsolate::new(CapabilitySet::empty()));
        mock_b.register(main_id(), |_, _, _input| Ok(json!("base-b")));
        let isolate_b: Arc<dyn Isolate> = mock_b.clone();
        let runtime_b = block_on(Runtime::new(
            base("other-base-main"),
            isolate_b,
            effects_table(),
            ResourceLimits::default(),
        ))
        .unwrap();
        assert_ne!(fixture_a.runtime.base().digest(), runtime_b.base().digest());

        let report = fixture_a
            .runtime
            .submit(overlay("main/v2", vec![echo_grant()], &[]))
            .await;
        let admitted = report.into_admitted().expect("token minted against base A");

        let error = runtime_b.activate(admitted).await.unwrap_err();
        assert!(
            matches!(error, Error::StaleAdmission { .. }),
            "got {error:?}"
        );
        assert!(runtime_b.stack().is_empty());
        assert_eq!(
            runtime_b.invoke(&main_id(), valid_input()).await.unwrap(),
            json!("base-b")
        );
    });
}

#[test]
fn failed_load_at_activate_leaves_previous_generation_serving() {
    block_on(async {
        let fixture = fixture();
        let main = main_id();
        let generation_before = fixture.runtime.generation_id();

        // The overlay ships a `ghost` module with no mock handler: it is
        // admitted (no declared tests) but fails to load at activation.
        let report = fixture
            .runtime
            .submit(overlay("main/broken", vec![echo_grant()], &["ghost"]))
            .await;
        assert_eq!(
            report.outcome,
            AdmissionOutcome::Admitted,
            "checks: {:?}",
            report.checks
        );
        let admitted = report.into_admitted().unwrap();
        let error = fixture.runtime.activate(admitted).await.unwrap_err();
        assert!(matches!(error, Error::LoadFailed(_)), "got {error:?}");
        assert!(error.to_string().contains("ghost"), "got {error}");

        assert_eq!(fixture.runtime.generation_id(), generation_before);
        assert!(fixture.runtime.stack().is_empty());
        assert_eq!(
            fixture.runtime.invoke(&main, valid_input()).await.unwrap(),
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
            .submit(overlay("main/broken", vec![echo_grant()], &["ghost"]))
            .await;
        fixture
            .runtime
            .activate(report.into_admitted().unwrap())
            .await
            .unwrap();
        assert_eq!(
            fixture.runtime.invoke(&main, valid_input()).await.unwrap(),
            json!("fixed")
        );
    });
}

#[test]
fn runtime_withholds_wrong_shaped_input_and_output() {
    block_on(async {
        let calls = Arc::new(AtomicUsize::new(0));
        let fixture = fixture_with_handler(Arc::clone(&calls));
        let main = main_id();

        // Wrong-shaped input never reaches the isolate.
        let error = fixture
            .runtime
            .invoke(&main, json!({"name": 3}))
            .await
            .unwrap_err();
        assert!(matches!(error, Error::Schema(_)), "got {error:?}");
        assert!(error.to_string().contains("input for slot"), "got {error}");
        assert_eq!(calls.load(Ordering::SeqCst), 0);

        // Valid input reaches the isolate; a wrong-shaped output is withheld.
        assert_eq!(
            fixture.runtime.invoke(&main, valid_input()).await.unwrap(),
            json!("base")
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        let report = fixture
            .runtime
            .submit(overlay("main/bad-output", vec![echo_grant()], &[]))
            .await;
        let admitted = report
            .into_admitted()
            .expect("admitted: output shape is a runtime check");
        let bad_calls = Arc::clone(&calls);
        fixture.mock.register(main.clone(), move |_, _, _input| {
            bad_calls.fetch_add(1, Ordering::SeqCst);
            Ok(json!(42))
        });
        fixture.runtime.activate(admitted).await.unwrap();
        let error = fixture
            .runtime
            .invoke(&main, valid_input())
            .await
            .unwrap_err();
        assert!(matches!(error, Error::Schema(_)), "got {error:?}");
        assert!(error.to_string().contains("output for slot"), "got {error}");
    });
}

/// A fixture whose serving `main` handler counts its invocations.
fn fixture_with_handler(calls: Arc<AtomicUsize>) -> Fixture {
    let mock = Arc::new(MockIsolate::new(CapabilitySet::empty()));
    mock.register(main_id(), move |_, _, _input| {
        calls.fetch_add(1, Ordering::SeqCst);
        Ok(json!("base"))
    });
    let isolate: Arc<dyn Isolate> = mock.clone();
    let runtime = block_on(Runtime::new(
        base("base-main"),
        isolate,
        effects_table(),
        ResourceLimits::default(),
    ))
    .unwrap();
    Fixture { mock, runtime }
}

#[test]
fn module_calling_undeclared_effect_is_denied_at_runtime() {
    block_on(async {
        let fixture = fixture();
        let main = main_id();

        // Slot grants exec + echo; the overlay declares echo only, so its
        // layer must not be able to call exec even though the slot granted it.
        let report = fixture
            .runtime
            .submit(overlay("main/echo-only", vec![echo_grant()], &[]))
            .await;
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
            .register_async(main.clone(), move |effects, caps, input| {
                let echo = echo.clone();
                let exec = exec.clone();
                async move {
                    if input["name"] == json!("ok") {
                        effects
                            .call(&caps, &echo, &json!(null), input["name"].clone())
                            .await?;
                        Ok(json!("ok"))
                    } else {
                        effects
                            .call(&caps, &exec, &json!({"cmd": "echo"}), json!(null))
                            .await?;
                        Ok(json!("ran"))
                    }
                }
            });
        fixture.runtime.activate(admitted).await.unwrap();

        assert_eq!(
            fixture
                .runtime
                .invoke(&main, json!({"name": "ok"}))
                .await
                .unwrap(),
            json!("ok")
        );
        let error = fixture
            .runtime
            .invoke(&main, json!({"name": "please"}))
            .await
            .unwrap_err();
        assert!(
            matches!(error, Error::CapabilityDenied { .. }),
            "undeclared exec must be denied, got {error:?}"
        );
    });
}

#[test]
fn generation_budget_is_enforced_at_runtime() {
    block_on(async {
        let fixture = fixture();
        let main = main_id();
        // Ceiling 10 (and table/limits 100 defaults): the 11th echo call of
        // one invocation must be denied by the generation's forked table.
        let report = fixture
            .runtime
            .submit(overlay("main/chatty", vec![echo_grant()], &[]))
            .await;
        let admitted = report.into_admitted().unwrap();
        let echo = EffectName::new("echo").unwrap();
        fixture
            .mock
            .register_async(main.clone(), move |effects, caps, _input| {
                let echo = echo.clone();
                async move {
                    for _ in 0..11 {
                        effects
                            .call(&caps, &echo, &json!(null), json!(null))
                            .await?;
                    }
                    Ok(json!("done"))
                }
            });
        fixture.runtime.activate(admitted).await.unwrap();
        let error = fixture
            .runtime
            .invoke(&main, valid_input())
            .await
            .unwrap_err();
        assert!(
            matches!(error, Error::BudgetExhausted { limit: 10 }),
            "got {error:?}"
        );
    });
}

/// One-shot async gate: `wait()` pends until `open()`.
#[derive(Clone, Default)]
struct Gate {
    state: Arc<Mutex<(bool, Vec<Waker>)>>,
}

impl Gate {
    fn wait(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        let gate = self.clone();
        Box::pin(async move {
            std::future::poll_fn(|cx| {
                let mut state = gate.state.lock().unwrap();
                if state.0 {
                    Poll::Ready(())
                } else {
                    state.1.push(cx.waker().clone());
                    Poll::Pending
                }
            })
            .await
        })
    }

    fn open(&self) {
        let mut state = self.state.lock().unwrap();
        state.0 = true;
        for waker in state.1.drain(..) {
            waker.wake();
        }
    }

    fn is_open(&self) -> bool {
        self.state.lock().unwrap().0
    }
}

#[test]
fn in_flight_invoke_finishes_on_its_generation_during_swap() {
    block_on(async {
        let mock = Arc::new(MockIsolate::new(CapabilitySet::empty()));
        let entered = Gate::default();
        let release = Gate::default();
        let main = main_id();
        let entered_handler = entered.clone();
        let release_handler = release.clone();
        mock.register_async(main.clone(), move |_, _, _input| {
            let entered = entered_handler.clone();
            let release = release_handler.clone();
            async move {
                entered.open();
                release.wait().await;
                Ok(json!("v1"))
            }
        });
        let isolate: Arc<dyn Isolate> = mock.clone();
        let runtime = Runtime::new(
            base("base-main"),
            isolate,
            effects_table(),
            ResourceLimits::default(),
        )
        .await
        .unwrap();

        // Mint the v2 token before the in-flight call starts.
        let report = runtime
            .submit(overlay("main/v2", vec![echo_grant()], &[]))
            .await;
        let admitted = report.into_admitted().unwrap();

        // Start the v1 invoke and poll it once: the handler is entered
        // and parked on the release gate, so the invoke pends.
        let mut inflight_call = Box::pin(runtime.invoke(&main, valid_input()));
        assert!(matches!(
            inflight_call
                .as_mut()
                .poll(&mut Context::from_waker(Waker::noop())),
            Poll::Pending
        ));
        assert!(entered.is_open());

        // Swap generations while v1 is in flight; invoke does not block on load.
        mock.register(main.clone(), |_, _, _input| Ok(json!("v2")));
        runtime.activate(admitted).await.unwrap();

        release.open();
        assert_eq!(inflight_call.await.unwrap(), json!("v1"));
        assert_eq!(
            runtime.invoke(&main, valid_input()).await.unwrap(),
            json!("v2")
        );
    });
}

#[test]
fn extends_submit_activate_invoke_drop_round_trip() {
    block_on(async {
        let fixture = fixture();
        let main = main_id();

        let report = fixture
            .runtime
            .submit(extending_overlay("main/ext-a", vec![echo_grant()]))
            .await;
        assert_eq!(
            report.outcome,
            AdmissionOutcome::Admitted,
            "checks: {:?}",
            report.checks
        );
        let admitted = report.into_admitted().unwrap();
        // Mock handlers are keyed by guest id: registering `main`
        // serves the head of the chain after activation (the mock has
        // no source-level `clay:prev`; chain execution is covered by
        // the QuickJS suite).
        fixture
            .mock
            .register(main.clone(), |_, _, _input| Ok(json!("ext-a")));
        fixture.runtime.activate(admitted).await.unwrap();
        assert_eq!(
            fixture.runtime.stack(),
            vec![OverlayName::new("main/ext-a").unwrap()]
        );
        assert_eq!(
            fixture.runtime.invoke(&main, valid_input()).await.unwrap(),
            json!("ext-a")
        );

        fixture
            .mock
            .register(main.clone(), |_, _, _input| Ok(json!("base")));
        fixture
            .runtime
            .drop(&OverlayName::new("main/ext-a").unwrap())
            .await
            .unwrap();
        assert!(fixture.runtime.stack().is_empty());
        assert_eq!(
            fixture.runtime.invoke(&main, valid_input()).await.unwrap(),
            json!("base")
        );
    });
}

#[test]
fn replaces_after_extends_is_rejected_at_activate() {
    block_on(async {
        let fixture = fixture();
        let main = main_id();

        let report = fixture
            .runtime
            .submit(extending_overlay("main/ext-a", vec![echo_grant()]))
            .await;
        fixture
            .mock
            .register(main.clone(), |_, _, _input| Ok(json!("ext-a")));
        fixture
            .runtime
            .activate(report.into_admitted().unwrap())
            .await
            .unwrap();

        // A replaces overlay admits cleanly on its own…
        let report = fixture
            .runtime
            .submit(overlay("main/replacer", vec![echo_grant()], &[]))
            .await;
        assert_eq!(report.outcome, AdmissionOutcome::Admitted);
        let admitted = report.into_admitted().unwrap();
        fixture
            .mock
            .register(main.clone(), |_, _, _input| Ok(json!("replaced")));
        // …but cannot activate on top of the extends chain.
        let error = fixture.runtime.activate(admitted).await.unwrap_err();
        assert!(
            matches!(error, Error::ReplaceAfterExtends(_)),
            "got {error:?}"
        );
        assert_eq!(
            fixture.runtime.stack(),
            vec![OverlayName::new("main/ext-a").unwrap()]
        );
        fixture
            .mock
            .register(main.clone(), |_, _, _input| Ok(json!("ext-a")));
        assert_eq!(
            fixture.runtime.invoke(&main, valid_input()).await.unwrap(),
            json!("ext-a")
        );
    });
}

// ---------------------------------------------------------------------------
// A4: Runtime::inspect / inspect_json
// ---------------------------------------------------------------------------

fn secret_grant() -> CapabilityGrant {
    CapabilityGrant::new(EffectName::new("secret").unwrap(), json!(null))
}

fn lint_id() -> ModuleId {
    ModuleId::new("lint").unwrap()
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

/// A named-base fixture identical across calls (for golden JSON).
fn named_fixture() -> Fixture {
    let mock = Arc::new(MockIsolate::new(CapabilitySet::empty()));
    mock.register(main_id(), |_, _, _input| Ok(json!("base")));
    let slots: Vec<Slot> = base("base-main").slots().values().cloned().collect();
    let named = Base::new_named("test/base", Version::new(0, 1, 0), slots).unwrap();
    let isolate: Arc<dyn Isolate> = mock.clone();
    let runtime = block_on(Runtime::new(
        named,
        isolate,
        effects_table(),
        ResourceLimits::default(),
    ))
    .unwrap();
    Fixture { mock, runtime }
}

/// One rejected submit followed by one admitted+activated overlay:
/// the identical history applied to two identical runtimes.
async fn drive_inspect_history(fixture: &Fixture) {
    let rejected = fixture
        .runtime
        .submit(overlay("main/needs-secret", vec![secret_grant()], &[]))
        .await;
    assert_eq!(rejected.outcome, AdmissionOutcome::Rejected);

    let report = fixture
        .runtime
        .submit(overlay("main/v2", vec![echo_grant()], &[]))
        .await;
    assert_eq!(
        report.outcome,
        AdmissionOutcome::Admitted,
        "checks: {:?}",
        report.checks
    );
    fixture
        .mock
        .register(main_id(), |_, _, _input| Ok(json!("overlay")));
    fixture
        .runtime
        .activate(report.into_admitted().unwrap())
        .await
        .unwrap();
}

#[test]
fn inspect_json_is_byte_stable_across_identical_runtimes_and_repeated_calls() {
    block_on(async {
        let a = named_fixture();
        let b = named_fixture();
        drive_inspect_history(&a).await;
        drive_inspect_history(&b).await;

        let json_a = a.runtime.inspect_json().unwrap();
        let json_b = b.runtime.inspect_json().unwrap();
        assert_eq!(
            json_a, json_b,
            "identical runtimes must serialize identically"
        );
        assert_eq!(
            json_a,
            a.runtime.inspect_json().unwrap(),
            "repeated calls must be byte-stable"
        );

        let snapshot = a.runtime.inspect();
        assert_eq!(
            serde_json::from_str::<RuntimeSnapshot>(&json_a).unwrap(),
            snapshot,
            "inspect_json must round-trip to inspect"
        );
        assert_eq!(snapshot.base_name.as_deref(), Some("test/base"));
        assert_eq!(snapshot.base_version, Some(Version::new(0, 1, 0)));
        assert_eq!(snapshot.base_digest, *a.runtime.base().digest());
        assert_eq!(snapshot.generation, a.runtime.generation_id());
        assert_eq!(snapshot.active_overlays.len(), 1);
        assert_eq!(
            snapshot.active_overlays[0].name,
            OverlayName::new("main/v2").unwrap()
        );
        assert!(snapshot.active_overlays[0].is_replaces());
        assert_eq!(snapshot.active_overlays[0].slot(), &main_id());

        let main_slot = snapshot.slots.get(&main_id()).expect("main slot");
        assert_eq!(main_slot.parent_slot, None);
        assert_eq!(main_slot.declared_by, None);
        let kinds: Vec<LayerKind> = main_slot.layers.iter().map(|layer| layer.kind).collect();
        assert_eq!(kinds, vec![LayerKind::Base, LayerKind::Replaces]);
        assert_eq!(main_slot.layers[0].vm_name, "clay:base/main");
        assert_eq!(main_slot.layers[1].vm_name, "clay:layer/main/v2@0.1.0/main");
        assert_eq!(
            main_slot.layers[1].overlay,
            Some(OverlayName::new("main/v2").unwrap())
        );

        // Both submits are in the history, in order; the admitted
        // entry's token is stripped so inspection cannot leak it.
        assert_eq!(snapshot.admissions.len(), 2);
        assert_eq!(snapshot.admissions[0].outcome, AdmissionOutcome::Rejected);
        assert_eq!(snapshot.admissions[1].outcome, AdmissionOutcome::Admitted);
        assert!(snapshot.admissions[1].admitted.is_none());
    });
}

#[test]
fn rejected_submit_appears_in_inspect_admissions_with_failing_reason() {
    block_on(async {
        let fixture = fixture();
        assert!(fixture.runtime.inspect().admissions.is_empty());

        let report = fixture
            .runtime
            .submit(overlay("main/needs-secret", vec![secret_grant()], &[]))
            .await;
        assert_eq!(report.outcome, AdmissionOutcome::Rejected);
        let returned_reason = report
            .check(CheckKind::Capability)
            .unwrap()
            .reason
            .clone()
            .expect("returned report carries a reason");

        let snapshot = fixture.runtime.inspect();
        assert_eq!(snapshot.admissions.len(), 1);
        let stored = &snapshot.admissions[0];
        assert_eq!(stored.outcome, AdmissionOutcome::Rejected);
        assert!(!stored.is_admitted());
        assert!(stored.admitted.is_none());
        assert_eq!(
            stored.overlay.manifest.name,
            OverlayName::new("main/needs-secret").unwrap()
        );
        let check = stored
            .check(CheckKind::Capability)
            .expect("capability check ran");
        assert_eq!(check.outcome, CheckOutcome::Fail);
        let reason = check
            .reason
            .as_ref()
            .expect("failing check carries a reason");
        assert_eq!(reason, &returned_reason);
        assert!(reason.contains("secret"), "reason: {reason}");

        // A later admitted submit appends after the rejection.
        let report = fixture
            .runtime
            .submit(overlay("main/v2", vec![echo_grant()], &[]))
            .await;
        assert_eq!(report.outcome, AdmissionOutcome::Admitted);
        let snapshot = fixture.runtime.inspect();
        assert_eq!(snapshot.admissions.len(), 2);
        assert_eq!(snapshot.admissions[0].outcome, AdmissionOutcome::Rejected);
        assert_eq!(snapshot.admissions[1].outcome, AdmissionOutcome::Admitted);
        assert!(snapshot.admissions[1].admitted.is_none());
    });
}

fn declaring_overlay() -> Overlay {
    let declared = DeclaredSlot::new(
        lint_id(),
        Some(main_id()),
        lint_input_schema(),
        lint_output_schema(),
        CapabilitySet::empty(),
        5,
    );
    let manifest = OverlayManifest::builder(
        OverlayName::new("main/add-lint").unwrap(),
        Version::new(0, 1, 0),
    )
    .extends(main_id())
    .input_schema(input_schema())
    .output_schema(output_schema())
    .declares_slot(declared)
    .build()
    .unwrap();
    Overlay::new(
        manifest,
        vec![
            Module::js(main_id(), "overlay-main"),
            Module::js(lint_id(), "lint-src"),
        ],
    )
}

#[test]
fn inspect_reflects_activate_and_drop_including_declared_subslots() {
    block_on(async {
        let fixture = fixture();
        let main = main_id();
        let lint = lint_id();

        // Initially: only the base slot, one base layer.
        let snapshot = fixture.runtime.inspect();
        assert!(snapshot.active_overlays.is_empty());
        assert_eq!(
            snapshot.slots.keys().cloned().collect::<Vec<_>>(),
            vec![main.clone()]
        );
        let main_slot = snapshot.slots.get(&main).unwrap();
        assert_eq!(main_slot.parent_slot, None);
        assert_eq!(main_slot.declared_by, None);
        assert!(!main_slot.is_declared());
        assert_eq!(main_slot.budget_ceiling, 10);
        assert_eq!(main_slot.budget, 10);
        let grant_effects: Vec<&str> = main_slot
            .effective_grants
            .iter()
            .map(|grant| grant.effect.as_str())
            .collect();
        assert_eq!(grant_effects, vec!["echo", "exec"], "grants are sorted");
        assert_eq!(main_slot.layers.len(), 1);
        assert_eq!(main_slot.layers[0].kind, LayerKind::Base);
        assert_eq!(main_slot.layers[0].vm_name, "clay:base/main");
        assert_eq!(main_slot.layers[0].overlay, None);
        assert_eq!(main_slot.layers[0].origin(), None);

        // Activate the declarer: `lint` appears as a declared
        // sub-slot and `main` gains an extends layer.
        let report = fixture.runtime.submit(declaring_overlay()).await;
        assert_eq!(
            report.outcome,
            AdmissionOutcome::Admitted,
            "checks: {:?}",
            report.checks
        );
        fixture
            .mock
            .register(lint.clone(), |_, _, _input| Ok(json!("lint")));
        fixture
            .runtime
            .activate(report.into_admitted().unwrap())
            .await
            .unwrap();

        let snapshot = fixture.runtime.inspect();
        assert_eq!(snapshot.active_overlays.len(), 1);
        assert_eq!(
            snapshot.active_overlays[0].name,
            OverlayName::new("main/add-lint").unwrap()
        );
        assert!(snapshot.active_overlays[0].is_extends());
        assert_eq!(
            snapshot.slots.keys().cloned().collect::<Vec<_>>(),
            vec![lint.clone(), main.clone()],
            "slots are keyed in sorted order"
        );

        let lint_slot = snapshot.slots.get(&lint).expect("declared lint slot");
        assert!(lint_slot.is_declared());
        assert_eq!(lint_slot.parent_slot, Some(main.clone()));
        assert_eq!(
            lint_slot.declared_by,
            Some(OverlayName::new("main/add-lint").unwrap())
        );
        assert_eq!(lint_slot.input_schema, lint_input_schema());
        assert_eq!(lint_slot.output_schema, lint_output_schema());
        assert_eq!(lint_slot.budget_ceiling, 5);
        assert_eq!(lint_slot.budget, 5);
        assert!(lint_slot.grants.is_empty());
        assert!(lint_slot.effective_grants.is_empty());
        assert_eq!(lint_slot.layers.len(), 1);
        assert_eq!(lint_slot.layers[0].kind, LayerKind::Declared);
        assert_eq!(
            lint_slot.layers[0].vm_name,
            "clay:layer/main/add-lint@0.1.0/lint"
        );
        assert_eq!(
            lint_slot.layers[0].origin(),
            Some(&OverlayName::new("main/add-lint").unwrap())
        );
        assert_eq!(lint_slot.layers[0].version, Some(Version::new(0, 1, 0)));
        assert_eq!(lint_slot.layers[0].budget, 5);

        let main_slot = snapshot.slots.get(&main).unwrap();
        let kinds: Vec<LayerKind> = main_slot.layers.iter().map(|layer| layer.kind).collect();
        assert_eq!(kinds, vec![LayerKind::Base, LayerKind::Extends]);

        // Drop the declarer: the sub-slot disappears with it and
        // `main` is a single base layer again.
        fixture
            .runtime
            .drop(&OverlayName::new("main/add-lint").unwrap())
            .await
            .unwrap();
        let snapshot = fixture.runtime.inspect();
        assert!(snapshot.active_overlays.is_empty());
        assert_eq!(
            snapshot.slots.keys().cloned().collect::<Vec<_>>(),
            vec![main.clone()]
        );
        let main_slot = snapshot.slots.get(&main).unwrap();
        assert_eq!(main_slot.layers.len(), 1);
        assert_eq!(main_slot.layers[0].kind, LayerKind::Base);
    });
}

#[test]
fn inspect_admissions_history_is_bounded_oldest_dropped() {
    block_on(async {
        let fixture = fixture();
        for index in 0..70 {
            let name = format!("main/bad-{index}");
            let report = fixture
                .runtime
                .submit(overlay(&name, vec![secret_grant()], &[]))
                .await;
            assert_eq!(report.outcome, AdmissionOutcome::Rejected);
        }
        let snapshot = fixture.runtime.inspect();
        assert_eq!(snapshot.admissions.len(), MAX_ADMISSION_HISTORY);
        assert_eq!(MAX_ADMISSION_HISTORY, 64);
        // 70 submits, cap 64: the first six (#0..=#5) were dropped.
        assert_eq!(
            snapshot.admissions.first().unwrap().overlay.manifest.name,
            OverlayName::new("main/bad-6").unwrap()
        );
        assert_eq!(
            snapshot.admissions.last().unwrap().overlay.manifest.name,
            OverlayName::new("main/bad-69").unwrap()
        );
        assert!(snapshot
            .admissions
            .iter()
            .all(|report| report.outcome == AdmissionOutcome::Rejected));
    });
}
