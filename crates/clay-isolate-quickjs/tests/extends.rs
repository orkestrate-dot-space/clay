//! A2 stacking suite: `extends` chains and `clay:prev` on QuickJS.
//!
//! (a) a 3-layer chain transforms through `prev()`, (b) per-layer
//! effects isolation across the chain, (c) dropping the middle layer
//! rebinds `prev`, (d) base/replaces `clay:prev` imports rejected,
//! (e) replaces-after-extends rejected at activate.

use std::sync::Arc;

use clay_core::{
    compose, AdmissionOutcome, Base, CapabilityGrant, CapabilityId, CheckKind, EffectName,
    EffectSpec, EffectTable, Error, Isolate, Module, ModuleId, Overlay, OverlayManifest,
    OverlayName, ResourceLimits, RollbackClass, Runtime, Slot, Version,
};
use clay_isolate_quickjs::QuickJsIsolate;
use serde_json::{json, Value};

fn main_id() -> ModuleId {
    ModuleId::new("main").unwrap()
}

fn grant(effect: &str) -> CapabilityGrant {
    CapabilityGrant::new(EffectName::new(effect).unwrap(), json!(null))
}

fn base(source: &str) -> Base {
    let main = main_id();
    Base::new(vec![Slot::new(
        main.clone(),
        Module::js(main, source),
        json!(true),
        json!(true),
        vec![grant("a"), grant("b")],
        100,
    )
    .unwrap()])
    .unwrap()
}

fn effects_table() -> EffectTable {
    let table = EffectTable::new(100);
    for (effect, capability, prefix) in [("a", "a-cap", "a:"), ("b", "b-cap", "b:")] {
        table
            .register(
                EffectSpec::new(
                    EffectName::new(effect).unwrap(),
                    CapabilityId::new(capability).unwrap(),
                    json!(null),
                    json!(null),
                    RollbackClass::Idempotent,
                ),
                Arc::new(move |input: Value| {
                    Ok(json!(format!(
                        "{prefix}{}",
                        input.as_str().unwrap_or_default()
                    )))
                }),
            )
            .unwrap();
    }
    table
}

async fn runtime(base_source: &str) -> Runtime {
    let isolate: Arc<dyn Isolate> = Arc::new(QuickJsIsolate::new());
    Runtime::new(
        base(base_source),
        isolate,
        effects_table(),
        ResourceLimits::default(),
    )
    .await
    .unwrap()
}

fn overlay(name: &str, extends: bool, source: &str, grants: Vec<CapabilityGrant>) -> Overlay {
    let builder = OverlayManifest::builder(OverlayName::new(name).unwrap(), Version::new(0, 1, 0))
        .input_schema(json!(true))
        .output_schema(json!(true))
        .required_capabilities(grants);
    let builder = if extends {
        builder.extends(main_id())
    } else {
        builder.replaces(main_id())
    };
    Overlay::new(
        builder.build().unwrap(),
        vec![Module::js(main_id(), source)],
    )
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

const BASE_WRAP: &str =
    "export default function main(input, effects) { return \"base(\" + input + \")\"; }";
const A_WRAP: &str = "import prev from \"clay:prev\";\n\
    export default async function main(input, effects) {\
        return \"A[\" + (await prev(input + \"<a\")) + \"]\";\
    }";
const B_WRAP: &str = "import prev from \"clay:prev\";\n\
    export default async function main(input, effects) {\
        return \"B[\" + (await prev(input + \"<b\")) + \"]\";\
    }";

#[tokio::test(flavor = "current_thread")]
async fn three_layer_chain_transforms_through_prev() {
    let runtime = runtime(BASE_WRAP).await;
    let main = main_id();
    assert_eq!(
        runtime.invoke(&main, json!("x")).await.unwrap(),
        json!("base(x)")
    );

    submit_activate(&runtime, overlay("main/a", true, A_WRAP, vec![])).await;
    assert_eq!(
        runtime.invoke(&main, json!("x")).await.unwrap(),
        json!("A[base(x<a)]")
    );

    submit_activate(&runtime, overlay("main/b", true, B_WRAP, vec![])).await;
    assert_eq!(
        runtime.invoke(&main, json!("x")).await.unwrap(),
        json!("B[A[base(x<b<a)]]")
    );
}

#[tokio::test(flavor = "current_thread")]
async fn direct_load_chain_executes_through_prev() {
    // Plain `load` (no Runtime): per-layer grants come from the
    // composed stack itself.
    let stack = Arc::new(
        compose(
            &base(BASE_WRAP),
            &[
                overlay("main/a", true, A_WRAP, vec![grant("b")]),
                overlay("main/b", true, B_WRAP, vec![]),
            ],
        )
        .unwrap(),
    );
    let generation = QuickJsIsolate::new()
        .load(stack, effects_table(), ResourceLimits::default())
        .await
        .unwrap();
    assert_eq!(
        generation.invoke(&main_id(), json!("x")).await.unwrap(),
        json!("B[A[base(x<b<a)]]")
    );
}

const BASE_EFFECTS: &str = "export default async function main(input, effects) {\
    const out = { from: \"base\", hasA: typeof effects.a === \"function\", hasB: typeof effects.b === \"function\" };\
    try { out.a = await effects.a(\"base-call\"); } catch (e) { out.aError = e.message; }\
    return out;\
}";
const A_EFFECTS: &str = "import prev from \"clay:prev\";\n\
    export default async function main(input, effects) {\
        const out = { from: \"a\", hasA: typeof effects.a === \"function\", hasB: typeof effects.b === \"function\" };\
        try { out.b = await effects.b(\"a-call\"); } catch (e) { out.bError = e.message; }\
        try { out.aAttempt = await effects.a(\"a-call\"); } catch (e) { out.aAttempt = \"denied\"; }\
        out.prev = await prev(input);\
        return out;\
    }";
const B_EFFECTS: &str = "import prev from \"clay:prev\";\n\
    export default async function main(input, effects) {\
        const out = { from: \"b\", hasA: typeof effects.a === \"function\", hasB: typeof effects.b === \"function\" };\
        try { out.aAttempt = await effects.a(\"b-call\"); } catch (e) { out.aAttempt = \"denied\"; }\
        try { out.bAttempt = await effects.b(\"b-call\"); } catch (e) { out.bAttempt = \"denied\"; }\
        out.prev = await prev(input);\
        return out;\
    }";

#[tokio::test(flavor = "current_thread")]
async fn per_layer_effects_isolation_in_extends_chain() {
    // Slot grants {a, b}; base carries both, A declares {b} only,
    // B declares nothing. Each layer must run with its own grants:
    // B cannot call a or b, A cannot call a, and base still calls a
    // when reached through prev().
    let runtime = runtime(BASE_EFFECTS).await;
    submit_activate(
        &runtime,
        overlay("main/a", true, A_EFFECTS, vec![grant("b")]),
    )
    .await;
    submit_activate(&runtime, overlay("main/b", true, B_EFFECTS, vec![])).await;

    let result = runtime.invoke(&main_id(), json!(null)).await.unwrap();
    // B: no effects of its own.
    assert_eq!(result["from"], "b");
    assert_eq!(result["hasA"], false, "got {result}");
    assert_eq!(result["hasB"], false, "got {result}");
    assert_eq!(result["aAttempt"], "denied", "got {result}");
    assert_eq!(result["bAttempt"], "denied", "got {result}");
    // A (via prev): has b, not a.
    let a = &result["prev"];
    assert_eq!(a["from"], "a", "got {result}");
    assert_eq!(a["hasA"], false, "got {result}");
    assert_eq!(a["hasB"], true, "got {result}");
    assert_eq!(a["b"], "b:a-call", "got {result}");
    assert_eq!(a["aAttempt"], "denied", "got {result}");
    // Base (via A's prev): still calls a with its own grants, even
    // though neither extender above it holds `a`.
    let base_layer = &a["prev"];
    assert_eq!(base_layer["from"], "base", "got {result}");
    assert_eq!(base_layer["hasA"], true, "got {result}");
    assert_eq!(base_layer["a"], "a:base-call", "got {result}");
}

#[tokio::test(flavor = "current_thread")]
async fn dropping_middle_overlay_rebinds_prev_to_base() {
    let runtime = runtime(BASE_WRAP).await;
    let main = main_id();
    submit_activate(&runtime, overlay("main/a", true, A_WRAP, vec![])).await;
    submit_activate(&runtime, overlay("main/b", true, B_WRAP, vec![])).await;
    assert_eq!(
        runtime.invoke(&main, json!("x")).await.unwrap(),
        json!("B[A[base(x<b<a)]]")
    );

    runtime
        .drop(&OverlayName::new("main/a").unwrap())
        .await
        .unwrap();
    assert_eq!(runtime.stack(), vec![OverlayName::new("main/b").unwrap()]);
    // B's prev now binds straight to base.
    assert_eq!(
        runtime.invoke(&main, json!("x")).await.unwrap(),
        json!("B[base(x<b)]")
    );
}

#[tokio::test(flavor = "current_thread")]
async fn base_importing_clay_prev_is_rejected() {
    let isolate: Arc<dyn Isolate> = Arc::new(QuickJsIsolate::new());
    let bad_base = base(
        "import prev from \"clay:prev\";\n\
         export default function main(input, effects) { return prev(input); }",
    );
    let result = Runtime::new(
        bad_base,
        isolate,
        effects_table(),
        ResourceLimits::default(),
    )
    .await;
    assert!(
        matches!(result, Err(Error::InvalidPrevImport { .. })),
        "expected InvalidPrevImport"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn replaces_importing_clay_prev_is_rejected() {
    let runtime = runtime(BASE_WRAP).await;
    let report = runtime
        .submit(overlay(
            "main/bad-replaces",
            false,
            "import prev from \"clay:prev\";\n\
             export default function main(input, effects) { return prev(input); }",
            vec![],
        ))
        .await;
    assert_eq!(report.outcome, AdmissionOutcome::Rejected);
    assert!(report.admitted.is_none());
    let check = report.check(CheckKind::Schema).expect("schema check ran");
    assert!(
        check.reason.as_ref().unwrap().contains("clay:prev"),
        "got {check:?}"
    );
    assert!(runtime.stack().is_empty());
    assert_eq!(
        runtime.invoke(&main_id(), json!("x")).await.unwrap(),
        json!("base(x)")
    );
}

#[tokio::test(flavor = "current_thread")]
async fn replaces_after_extends_is_rejected_at_activate() {
    let runtime = runtime(BASE_WRAP).await;
    let main = main_id();
    submit_activate(&runtime, overlay("main/a", true, A_WRAP, vec![])).await;

    // The replaces overlay admits on its own…
    let report = runtime
        .submit(overlay(
            "main/replacer",
            false,
            "export default function main(input, effects) { return \"replaced(\" + input + \")\"; }",
            vec![],
        ))
        .await;
    assert_eq!(report.outcome, AdmissionOutcome::Admitted);
    // …but cannot activate on top of the extends chain.
    let error = runtime
        .activate(report.into_admitted().unwrap())
        .await
        .unwrap_err();
    assert!(
        matches!(error, Error::ReplaceAfterExtends(_)),
        "got {error:?}"
    );
    assert_eq!(runtime.stack(), vec![OverlayName::new("main/a").unwrap()]);
    assert_eq!(
        runtime.invoke(&main, json!("x")).await.unwrap(),
        json!("A[base(x<a)]")
    );
}
