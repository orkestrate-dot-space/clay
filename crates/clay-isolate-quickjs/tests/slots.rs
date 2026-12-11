//! A3 cross-slot suite: capability-safe `clay:slot/<slot>` calls on
//! QuickJS.
//!
//! (a) a granted caller cannot leak authority into a grants-empty
//! callee, (b) an overlay declaring a `lint` sub-slot and extending
//! `main` to call it works end-to-end and a second overlay can
//! replaces/extends `lint`, (c) dropping the declarer removes `lint`
//! (blocked while a dependent overlay is active), (e) wrong-shaped
//! cross-slot input/output fails with a schema error — plus nested
//! and concurrent (`Promise.all`) calls proving effects are keyed by
//! target layer, and a missing-slot load failure.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use clay_core::{
    AdmissionOutcome, Base, CapabilityGrant, CapabilityId, CapabilitySet, DeclaredSlot, EffectName,
    EffectSpec, EffectTable, Error, Isolate, Module, ModuleId, Overlay, OverlayManifest,
    OverlayName, ResourceLimits, RollbackClass, Runtime, Slot, Version,
};
use clay_isolate_quickjs::QuickJsIsolate;
use serde_json::{json, Value};

fn main_id() -> ModuleId {
    ModuleId::new("main").unwrap()
}

fn b_id() -> ModuleId {
    ModuleId::new("b").unwrap()
}

fn lint_id() -> ModuleId {
    ModuleId::new("lint").unwrap()
}

fn grant(effect: &str) -> CapabilityGrant {
    CapabilityGrant::new(EffectName::new(effect).unwrap(), json!(null))
}

fn text_object_schema() -> Value {
    json!({
        "type": "object",
        "properties": {"text": {"type": "string"}},
        "required": ["text"],
        "additionalProperties": false
    })
}

fn v_object_schema() -> Value {
    json!({
        "type": "object",
        "properties": {"v": {"type": "string"}},
        "required": ["v"],
        "additionalProperties": false
    })
}

fn effects_table() -> EffectTable {
    let table = EffectTable::new(100);
    table
        .register(
            EffectSpec::new(
                EffectName::new("exec").unwrap(),
                CapabilityId::new("exec-cap").unwrap(),
                json!(null),
                json!(null),
                RollbackClass::NonRollbackable,
            ),
            Arc::new(|input: Value| {
                Ok(json!(format!("ran:{}", input.as_str().unwrap_or_default())))
            }),
        )
        .unwrap();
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
}

fn slot(
    id: ModuleId,
    source: &str,
    input_schema: Value,
    output_schema: Value,
    grants: Vec<CapabilityGrant>,
) -> Slot {
    Slot::new(
        id.clone(),
        Module::js(id, source),
        input_schema,
        output_schema,
        grants,
        100,
    )
    .unwrap()
}

async fn make_runtime(base: Base) -> Runtime {
    make_runtime_with_table(base, effects_table()).await
}

async fn make_runtime_with_table(base: Base, table: EffectTable) -> Runtime {
    let isolate: Arc<dyn Isolate> = Arc::new(QuickJsIsolate::new());
    Runtime::new(base, isolate, table, ResourceLimits::default())
        .await
        .unwrap()
}

async fn submit_activate(runtime: &Runtime, overlay: Overlay) {
    let report = runtime.submit(overlay).await;
    assert_eq!(
        report.outcome,
        AdmissionOutcome::Admitted,
        "checks: {:?}",
        report.checks
    );
    runtime
        .activate(report.into_admitted().unwrap())
        .await
        .unwrap();
}

fn lint_declared() -> DeclaredSlot {
    DeclaredSlot::new(
        lint_id(),
        Some(main_id()),
        text_object_schema(),
        json!({"type": "string"}),
        CapabilitySet::empty(),
        10,
    )
}

const BASE_MAIN: &str =
    "export default function main(input, effects) { return \"base(\" + input + \")\"; }";
const DECLARER_MAIN: &str = "import lint from \"clay:slot/lint\";\n\
    import prev from \"clay:prev\";\n\
    export default async function main(input, effects) {\
        const lintText = await lint({ text: input });\
        return (await prev(input)) + \" +lint:\" + lintText;\
    }";
const LINT_V1: &str =
    "export default function lint(input, effects) { return \"lint(\" + input.text + \")\"; }";
const LINT_V2: &str =
    "export default function lint(input, effects) { return \"lint-v2(\" + input.text + \")\"; }";
const LINT_WRAP: &str = "import prev from \"clay:prev\";\n\
    export default async function lint(input, effects) {\
        return \"wrap[\" + (await prev(input)) + \"]\";\
    }";

fn declarer_overlay() -> Overlay {
    let manifest = OverlayManifest::builder(
        OverlayName::new("main/add-lint").unwrap(),
        Version::new(0, 1, 0),
    )
    .extends(main_id())
    .input_schema(json!(true))
    .output_schema(json!(true))
    .declares_slot(lint_declared())
    .build()
    .unwrap();
    Overlay::new(
        manifest,
        vec![
            Module::js(main_id(), DECLARER_MAIN),
            Module::js(lint_id(), LINT_V1),
        ],
    )
}

fn main_only_base() -> Base {
    Base::new(vec![slot(
        main_id(),
        BASE_MAIN,
        json!(true),
        json!(true),
        vec![grant("exec")],
    )])
    .unwrap()
}

#[tokio::test(flavor = "current_thread")]
async fn granted_caller_cannot_leak_authority_into_grants_empty_callee() {
    // (a) main (base grants {exec}) calls clay:slot/b; b (grants ∅)
    // runs and returns, but `effects.exec` inside b is undefined —
    // the caller's authority never leaks across the slot boundary.
    let main_source = "import bFn from \"clay:slot/b\";\n\
        export default async function main(input, effects) {\
            const before = typeof effects.exec;\
            const inner = await bFn({ text: \"hello\" });\
            return { mainExec: before, b: inner };\
        }";
    let b_source = "export default async function b(input, effects) {\
        let attempt = \"denied\";\
        try { await effects.exec(\"x\"); attempt = \"ALLOWED\"; } catch (e) { attempt = \"denied\"; }\
        return \"b(\" + input.text + \") execType=\" + typeof effects.exec + \" attempt=\" + attempt;\
    }";
    let base = Base::new(vec![
        slot(
            main_id(),
            main_source,
            json!(true),
            json!(true),
            vec![grant("exec")],
        ),
        slot(
            b_id(),
            b_source,
            text_object_schema(),
            json!({"type": "string"}),
            vec![],
        ),
    ])
    .unwrap();
    let runtime = make_runtime(base).await;

    let result = runtime.invoke(&main_id(), json!(null)).await.unwrap();
    assert_eq!(result["mainExec"], "function", "got {result}");
    assert_eq!(
        result["b"], "b(hello) execType=undefined attempt=denied",
        "got {result}"
    );

    // b invoked directly through Runtime::invoke also runs grants-empty.
    assert_eq!(
        runtime
            .invoke(&b_id(), json!({"text": "direct"}))
            .await
            .unwrap(),
        json!("b(direct) execType=undefined attempt=denied")
    );
}

#[tokio::test(flavor = "current_thread")]
async fn declared_lint_subslot_end_to_end_and_replaces() {
    // (b) the declarer extends main to call clay:slot/lint; a second
    // overlay then Replaces lint; both the cross-slot call and direct
    // Runtime::invoke on lint follow the head layer.
    let runtime = make_runtime(main_only_base()).await;
    let main = main_id();
    let lint = lint_id();
    assert_eq!(
        runtime.invoke(&main, json!("x")).await.unwrap(),
        json!("base(x)")
    );
    assert!(matches!(
        runtime.invoke(&lint, json!({"text": "x"})).await,
        Err(Error::ModuleNotFound(_))
    ));

    submit_activate(&runtime, declarer_overlay()).await;
    assert_eq!(
        runtime.invoke(&main, json!("x")).await.unwrap(),
        json!("base(x) +lint:lint(x)")
    );
    assert_eq!(
        runtime.invoke(&lint, json!({"text": "y"})).await.unwrap(),
        json!("lint(y)")
    );

    let replacer = {
        let manifest =
            OverlayManifest::builder(OverlayName::new("lint/v2").unwrap(), Version::new(0, 1, 0))
                .replaces(lint.clone())
                .input_schema(text_object_schema())
                .output_schema(json!({"type": "string"}))
                .build()
                .unwrap();
        Overlay::new(manifest, vec![Module::js(lint.clone(), LINT_V2)])
    };
    submit_activate(&runtime, replacer).await;
    assert_eq!(
        runtime.invoke(&main, json!("x")).await.unwrap(),
        json!("base(x) +lint:lint-v2(x)")
    );
    assert_eq!(
        runtime.invoke(&lint, json!({"text": "y"})).await.unwrap(),
        json!("lint-v2(y)")
    );
}

#[tokio::test(flavor = "current_thread")]
async fn dropping_declarer_blocked_by_dependent_then_removes_lint() {
    // (c) an Extends overlay on lint depends on the declarer: dropping
    // the declarer fails cleanly (previous generation keeps serving);
    // after dropping the dependent, dropping the declarer removes lint.
    let runtime = make_runtime(main_only_base()).await;
    let main = main_id();
    let lint = lint_id();
    submit_activate(&runtime, declarer_overlay()).await;

    let wrap = {
        let manifest = OverlayManifest::builder(
            OverlayName::new("lint/wrap").unwrap(),
            Version::new(0, 1, 0),
        )
        .extends(lint.clone())
        .input_schema(text_object_schema())
        .output_schema(json!({"type": "string"}))
        .build()
        .unwrap();
        Overlay::new(manifest, vec![Module::js(lint.clone(), LINT_WRAP)])
    };
    submit_activate(&runtime, wrap).await;
    assert_eq!(
        runtime.invoke(&main, json!("x")).await.unwrap(),
        json!("base(x) +lint:wrap[lint(x)]")
    );
    assert_eq!(
        runtime.invoke(&lint, json!({"text": "y"})).await.unwrap(),
        json!("wrap[lint(y)]")
    );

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
        runtime.invoke(&main, json!("x")).await.unwrap(),
        json!("base(x) +lint:wrap[lint(x)]")
    );

    runtime
        .drop(&OverlayName::new("lint/wrap").unwrap())
        .await
        .unwrap();
    assert_eq!(
        runtime.invoke(&main, json!("x")).await.unwrap(),
        json!("base(x) +lint:lint(x)")
    );

    runtime
        .drop(&OverlayName::new("main/add-lint").unwrap())
        .await
        .unwrap();
    assert!(runtime.stack().is_empty());
    assert_eq!(
        runtime.invoke(&main, json!("x")).await.unwrap(),
        json!("base(x)")
    );
    assert!(matches!(
        runtime.invoke(&lint, json!({"text": "x"})).await,
        Err(Error::ModuleNotFound(_))
    ));
}

#[tokio::test(flavor = "current_thread")]
async fn wrong_shaped_cross_slot_input_fails_with_schema_error() {
    // (e, input) the target must not run at all: b's echo effect is
    // never called when the wrapper's input validation rejects.
    // Note: `main` now also holds `echo` — under the clay:slot
    // capability-subset rule a caller must hold every reachable
    // grant of its callee, so this schema test's caller is granted
    // echo alongside `b` (previously grants-empty, which now fails
    // the load as capability escalation).
    let echo_calls = Arc::new(AtomicUsize::new(0));
    let table = EffectTable::new(100);
    let counter = Arc::clone(&echo_calls);
    table
        .register(
            EffectSpec::new(
                EffectName::new("echo").unwrap(),
                CapabilityId::new("echo-cap").unwrap(),
                json!(null),
                json!(null),
                RollbackClass::Idempotent,
            ),
            Arc::new(move |input: Value| {
                counter.fetch_add(1, Ordering::SeqCst);
                Ok(input)
            }),
        )
        .unwrap();
    let main_source = "import bFn from \"clay:slot/b\";\n\
        export default async function main(input, effects) {\
            return await bFn({ text: 42 });\
        }";
    let b_source = "export default async function b(input, effects) {\
        await effects.echo(input.text);\
        return \"b:\" + input.text;\
    }";
    let base = Base::new(vec![
        slot(
            main_id(),
            main_source,
            json!(true),
            json!(true),
            vec![grant("echo")],
        ),
        slot(
            b_id(),
            b_source,
            text_object_schema(),
            json!({"type": "string"}),
            vec![grant("echo")],
        ),
    ])
    .unwrap();
    let runtime = make_runtime_with_table(base, table).await;

    let error = runtime.invoke(&main_id(), json!(null)).await.unwrap_err();
    let message = error.to_string();
    assert!(
        message.contains("schema"),
        "expected schema error, got {error:?}"
    );
    assert!(
        message.contains("input for slot 'b'"),
        "expected input validation for slot b, got {message}"
    );
    assert_eq!(
        echo_calls.load(Ordering::SeqCst),
        0,
        "target slot must not run on wrong-shaped input"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn wrong_shaped_cross_slot_output_fails_with_schema_error() {
    // (e, output) b runs (its echo fires) but returns a number where
    // its output schema requires a string: the wrapper's output
    // validation rejects it, and direct Runtime::invoke on b withholds
    // the same wrong-shaped result with Error::Schema. Like the
    // input test, `main` holds `echo` so the clay:slot subset rule
    // admits the import and the schema behaviour is what is tested.
    let echo_calls = Arc::new(AtomicUsize::new(0));
    let table = EffectTable::new(100);
    let counter = Arc::clone(&echo_calls);
    table
        .register(
            EffectSpec::new(
                EffectName::new("echo").unwrap(),
                CapabilityId::new("echo-cap").unwrap(),
                json!(null),
                json!(null),
                RollbackClass::Idempotent,
            ),
            Arc::new(move |input: Value| {
                counter.fetch_add(1, Ordering::SeqCst);
                Ok(input)
            }),
        )
        .unwrap();
    let main_source = "import bFn from \"clay:slot/b\";\n\
        export default async function main(input, effects) {\
            return await bFn({ text: \"ok\" });\
        }";
    let b_source = "export default async function b(input, effects) {\
        await effects.echo(input.text);\
        return 42;\
    }";
    let base = Base::new(vec![
        slot(
            main_id(),
            main_source,
            json!(true),
            json!(true),
            vec![grant("echo")],
        ),
        slot(
            b_id(),
            b_source,
            text_object_schema(),
            json!({"type": "string"}),
            vec![grant("echo")],
        ),
    ])
    .unwrap();
    let runtime = make_runtime_with_table(base, table).await;

    let error = runtime.invoke(&main_id(), json!(null)).await.unwrap_err();
    let message = error.to_string();
    assert!(
        message.contains("schema"),
        "expected schema error, got {error:?}"
    );
    assert!(
        message.contains("output for slot 'b'"),
        "expected output validation for slot b, got {message}"
    );
    // The target ran (output validation happens after it returns);
    // its effect is not undone (I5).
    assert_eq!(echo_calls.load(Ordering::SeqCst), 1);

    let error = runtime
        .invoke(&b_id(), json!({"text": "ok"}))
        .await
        .unwrap_err();
    assert!(matches!(error, Error::Schema(_)), "got {error:?}");
    assert!(
        error.to_string().contains("output for slot 'b'"),
        "got {error}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn nested_and_concurrent_cross_slot_calls_keep_layer_effects() {
    // A(main) -> B -> C({echo}) nested, plus A calling B and C
    // concurrently via Promise.all: every layer runs under its own
    // head effects, keyed by layer VM name. Grants updated for the
    // clay:slot subset rule: callers must hold every reachable grant
    // of their callees, so main holds {exec, echo} and b holds
    // {echo} (previously main {exec} / b {}, which now fail to load
    // as capability escalation into c). The keying assertions are
    // unchanged: exec never leaks into b or c (`bExec`/`cExec`
    // stay undefined) even though main holds it.
    let main_source = "import bFn from \"clay:slot/b\";\n\
        import cFn from \"clay:slot/c\";\n\
        export default async function main(input, effects) {\
            const pair = await Promise.all([bFn({ v: \"B1\" }), cFn({ v: \"C1\" })]);\
            const second = await bFn({ v: \"B2\" });\
            return { execType: typeof effects.exec, b1: pair[0], c1: pair[1], b2: second };\
        }";
    let b_source = "import cFn from \"clay:slot/c\";\n\
        export default async function b(input, effects) {\
            const inner = await cFn({ v: input.v + \"-via-b\" });\
            return \"b(\" + input.v + \"->\" + inner + \") bExec=\" + typeof effects.exec;\
        }";
    let c_source = "export default async function c(input, effects) {\
        const echoed = await effects.echo(input.v);\
        return \"c(\" + echoed + \") cEcho=\" + typeof effects.echo + \" cExec=\" + typeof effects.exec;\
    }";
    let base = Base::new(vec![
        slot(
            main_id(),
            main_source,
            json!(true),
            json!(true),
            vec![grant("exec"), grant("echo")],
        ),
        slot(
            b_id(),
            b_source,
            v_object_schema(),
            json!({"type": "string"}),
            vec![grant("echo")],
        ),
        slot(
            ModuleId::new("c").unwrap(),
            c_source,
            v_object_schema(),
            json!({"type": "string"}),
            vec![grant("echo")],
        ),
    ])
    .unwrap();
    let runtime = make_runtime(base).await;

    let result = runtime.invoke(&main_id(), json!(null)).await.unwrap();
    assert_eq!(result["execType"], "function", "got {result}");
    assert_eq!(
        result["c1"], "c(C1) cEcho=function cExec=undefined",
        "got {result}"
    );
    assert_eq!(
        result["b1"], "b(B1->c(B1-via-b) cEcho=function cExec=undefined) bExec=undefined",
        "got {result}"
    );
    assert_eq!(
        result["b2"], "b(B2->c(B2-via-b) cEcho=function cExec=undefined) bExec=undefined",
        "got {result}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn helper_module_and_self_slot_imports_work() {
    // A helper (named-export, default-less slot module) importing
    // `clay:slot/b` loads and calls it; and a slot importing its own
    // `clay:slot/main` wrapper (a module cycle through the wrapper)
    // resolves to its head at call time.
    let main_source = "import { h } from \"helper\";\n\
        import selfFn from \"clay:slot/main\";\n\
        export default async function main(input, effects) {\
            if (input && input.inner) { return \"inner\"; }\
            const viaHelper = await h(input.text);\
            const viaSelf = await selfFn({ inner: true });\
            return viaHelper + \" self:\" + viaSelf;\
        }";
    let helper_source = "import bFn from \"clay:slot/b\";\n\
        export async function h(text) { return \"h(\" + (await bFn({ text })) + \")\"; }";
    let b_source =
        "export default function b(input, effects) { return \"b(\" + input.text + \")\"; }";
    let base = Base::new(vec![
        slot(main_id(), main_source, json!(true), json!(true), vec![]),
        slot(
            ModuleId::new("helper").unwrap(),
            helper_source,
            json!(true),
            json!(true),
            vec![],
        ),
        slot(
            b_id(),
            b_source,
            text_object_schema(),
            json!({"type": "string"}),
            vec![],
        ),
    ])
    .unwrap();
    let runtime = make_runtime(base).await;
    assert_eq!(
        runtime
            .invoke(&main_id(), json!({"text": "x"}))
            .await
            .unwrap(),
        json!("h(b(x)) self:inner")
    );
}

#[tokio::test(flavor = "current_thread")]
async fn missing_slot_import_fails_load() {
    let main_source = "import ghost from \"clay:slot/ghost\";\n\
        export default async function main(input, effects) { return ghost(input); }";
    let base = Base::new(vec![slot(
        main_id(),
        main_source,
        json!(true),
        json!(true),
        vec![],
    )])
    .unwrap();
    let isolate: Arc<dyn Isolate> = Arc::new(QuickJsIsolate::new());
    let result = Runtime::new(base, isolate, effects_table(), ResourceLimits::default()).await;
    let error = match result {
        Ok(_) => panic!("expected LoadFailed for missing clay:slot/ghost"),
        Err(error) => error,
    };
    assert!(
        matches!(error, Error::LoadFailed(_)),
        "expected LoadFailed, got {error:?}"
    );
    let message = error.to_string();
    assert!(message.contains("ghost"), "got {message}");
    assert!(message.contains("clay:slot"), "got {message}");
}

fn priv_id() -> ModuleId {
    ModuleId::new("priv").unwrap()
}

#[tokio::test(flavor = "current_thread")]
async fn zero_grant_slot_importing_privileged_slot_fails_load() {
    // Capability-subset rule (I2): a grants-empty layer importing
    // `clay:slot/priv`, whose reachable grants include `exec`,
    // fails the load as capability escalation — visibility of the
    // slot does not grant authority to exercise its effects.
    let main_source = "import privFn from \"clay:slot/priv\";\n\
        export default async function main(input, effects) { return privFn(input); }";
    let priv_source = "export default function priv(input, effects) { return \"priv\"; }";
    let base = Base::new(vec![
        slot(main_id(), main_source, json!(true), json!(true), vec![]),
        slot(
            priv_id(),
            priv_source,
            json!(true),
            json!(true),
            vec![grant("exec")],
        ),
    ])
    .unwrap();
    let isolate: Arc<dyn Isolate> = Arc::new(QuickJsIsolate::new());
    let result = Runtime::new(base, isolate, effects_table(), ResourceLimits::default()).await;
    let error = match result {
        Ok(_) => panic!("expected LoadFailed for capability escalation into 'priv'"),
        Err(error) => error,
    };
    assert!(
        matches!(error, Error::LoadFailed(_)),
        "expected LoadFailed, got {error:?}"
    );
    let message = error.to_string();
    assert!(message.contains("capability escalation"), "got {message}");
    assert!(message.contains("'exec'"), "got {message}");
    assert!(message.contains("'priv'"), "got {message}");
    assert!(message.contains("clay:base/main"), "got {message}");
}

#[tokio::test(flavor = "current_thread")]
async fn zero_grant_importer_fails_for_privileged_slot_with_zero_grant_extends_head() {
    // Transitive reachable-grants check: `priv`'s head is a
    // zero-grant extends layer, but its reachable grants are the
    // union across the chain — the base layer's `exec` is still
    // reachable (the head calls it via `clay:prev`). A zero-grant
    // importer of `clay:slot/priv` therefore still fails to load.
    let main_source = "export default function main(input, effects) { return \"main-base\"; }";
    let priv_source = "export default function priv(input, effects) { return \"priv-base\"; }";
    let base = Base::new(vec![
        slot(main_id(), main_source, json!(true), json!(true), vec![]),
        slot(
            priv_id(),
            priv_source,
            json!(true),
            json!(true),
            vec![grant("exec")],
        ),
    ])
    .unwrap();
    let runtime = make_runtime(base).await;

    // Zero-grant extends head on the privileged base (imports only
    // `clay:prev`, which is exempt from the subset check).
    let wrap_source = "import prev from \"clay:prev\";\n\
        export default async function priv(input, effects) {\
            return (await prev(input)) + \"+wrap\";\
        }";
    let wrap = {
        let manifest = OverlayManifest::builder(
            OverlayName::new("priv/wrap").unwrap(),
            Version::new(0, 1, 0),
        )
        .extends(priv_id())
        .input_schema(json!(true))
        .output_schema(json!(true))
        .build()
        .unwrap();
        Overlay::new(manifest, vec![Module::js(priv_id(), wrap_source)])
    };
    submit_activate(&runtime, wrap).await;
    assert_eq!(
        runtime.invoke(&priv_id(), json!(null)).await.unwrap(),
        json!("priv-base+wrap")
    );

    // A zero-grant replacer for `main` importing `clay:slot/priv`
    // admits (admission does not resolve clay:slot) but fails to
    // load at activation; the previous generation keeps serving.
    let call_priv_source = "import privFn from \"clay:slot/priv\";\n\
        export default async function main(input, effects) { return privFn(input); }";
    let caller = {
        let manifest = OverlayManifest::builder(
            OverlayName::new("main/call-priv").unwrap(),
            Version::new(0, 1, 0),
        )
        .replaces(main_id())
        .input_schema(json!(true))
        .output_schema(json!(true))
        .build()
        .unwrap();
        Overlay::new(manifest, vec![Module::js(main_id(), call_priv_source)])
    };
    let report = runtime.submit(caller).await;
    assert_eq!(
        report.outcome,
        AdmissionOutcome::Admitted,
        "checks: {:?}",
        report.checks
    );
    let error = runtime
        .activate(report.into_admitted().unwrap())
        .await
        .unwrap_err();
    assert!(
        matches!(error, Error::LoadFailed(_)),
        "expected LoadFailed, got {error:?}"
    );
    let message = error.to_string();
    assert!(message.contains("capability escalation"), "got {message}");
    assert!(message.contains("'exec'"), "got {message}");
    assert!(message.contains("'priv'"), "got {message}");
    assert!(message.contains("main/call-priv"), "got {message}");
    // Previous generation untouched.
    assert_eq!(
        runtime.stack(),
        vec![OverlayName::new("priv/wrap").unwrap()]
    );
    assert_eq!(
        runtime.invoke(&main_id(), json!(null)).await.unwrap(),
        json!("main-base")
    );
}

#[tokio::test(flavor = "current_thread")]
async fn declared_zero_budget_subslot_does_not_throttle_unrelated_slot() {
    // Budget-leak regression: the generation-wide budget used to be
    // the minimum over every layer/helper in the stack, so declaring
    // a sub-slot with budget 0 throttled even unrelated slots.
    // Per-layer budgets now bound only that layer's own calls: a
    // declared zero-budget sub-slot must not stop `main` (ceiling
    // 100) from making more than 2 (or 0) effect calls.
    let echo_loop = "export default async function main(input, effects) {\
        let n = 0;\
        for (let i = 0; i < 5; i++) { await effects.echo(null); n += 1; }\
        return n;\
    }";
    let base = Base::new(vec![slot(
        main_id(),
        echo_loop,
        json!(true),
        json!(true),
        vec![grant("echo")],
    )])
    .unwrap();
    let runtime = make_runtime(base).await;
    assert_eq!(
        runtime.invoke(&main_id(), json!(null)).await.unwrap(),
        json!(5)
    );

    let declared = DeclaredSlot::new(
        lint_id(),
        Some(main_id()),
        json!(true),
        json!(true),
        CapabilitySet::empty(),
        0,
    );
    let manifest = OverlayManifest::builder(
        OverlayName::new("main/add-lint-zero").unwrap(),
        Version::new(0, 1, 0),
    )
    .extends(main_id())
    .required_capabilities(vec![grant("echo")])
    .input_schema(json!(true))
    .output_schema(json!(true))
    .declares_slot(declared)
    .build()
    .unwrap();
    let overlay = Overlay::new(
        manifest,
        vec![
            Module::js(main_id(), echo_loop),
            Module::js(
                lint_id(),
                "export default function lint(input, effects) { return \"lint\"; }",
            ),
        ],
    );
    submit_activate(&runtime, overlay).await;
    assert_eq!(
        runtime.invoke(&main_id(), json!(null)).await.unwrap(),
        json!(5),
        "zero-budget declared sub-slot must not throttle unrelated slot 'main'"
    );
}
