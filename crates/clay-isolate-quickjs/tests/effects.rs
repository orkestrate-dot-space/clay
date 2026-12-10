//! Frozen per-layer effects objects and capability denial (1.2).

mod common;

use std::sync::Arc;

use clay_core::{
    CapabilitySet, EffectName, EffectSpec, EffectTable, Error, Isolate, RollbackClass,
};
use clay_isolate_quickjs::QuickJsIsolate;
use serde_json::json;

use common::{default_limits, echo_capabilities, echo_table, grant, module_id, stack};

#[tokio::test(flavor = "current_thread")]
async fn js_effect_call_round_trips_and_is_logged() {
    let main = module_id("main");
    let table = echo_table(100);
    let isolate = QuickJsIsolate::new().with_module_capabilities(main.clone(), echo_capabilities());
    let generation = isolate
        .load(
            stack(&[(
                "main",
                "export default async function main(input, effects) { return await effects.echo(input); }",
            )]),
            table.clone(),
            default_limits(),
        )
        .await
        .unwrap();
    let value = json!({"a": [1, 2], "b": "x"});
    assert_eq!(
        generation.invoke(&main, value).await.unwrap(),
        json!({"a": [1, 2], "b": "x"})
    );
    assert_eq!(table.call_count(), 1);
    assert_eq!(table.call_log()[0].effect, EffectName::new("echo").unwrap());
}

#[tokio::test(flavor = "current_thread")]
async fn handler_error_is_thrown_into_js_with_clay_message() {
    let main = module_id("main");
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
            Arc::new(|_input| Err(Error::InvokeFailed("handler boom".to_string()))),
        )
        .unwrap();
    let isolate = QuickJsIsolate::new().with_module_capabilities(main.clone(), echo_capabilities());
    let generation = isolate
        .load(
            stack(&[(
                "main",
                "export default async function main(input, effects) {\
                    try { return await effects.echo(input); }\
                    catch (e) { return { message: e.message }; }\
                 }",
            )]),
            table,
            default_limits(),
        )
        .await
        .unwrap();
    let result = generation.invoke(&main, json!(1)).await.unwrap();
    assert!(
        result["message"].as_str().unwrap().contains("handler boom"),
        "got {result}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn effects_object_is_frozen_null_prototype_and_immutable() {
    let main = module_id("main");
    let isolate = QuickJsIsolate::new().with_module_capabilities(main.clone(), echo_capabilities());
    let generation = isolate
        .load(
            stack(&[(
                "main",
                "export default async function main(input, effects) {\
                    const checks = {};\
                    checks.isFrozen = Object.isFrozen(effects);\
                    checks.protoIsNull = Object.getPrototypeOf(effects) === null;\
                    try { effects.echo = () => \"hacked\"; checks.assignThrew = false; }\
                    catch (e) { checks.assignThrew = true; }\
                    try { effects.injected = 1; checks.addThrew = false; }\
                    catch (e) { checks.addThrew = true; }\
                    try { delete effects.echo; checks.deleteThrew = false; }\
                    catch (e) { checks.deleteThrew = true; }\
                    checks.stillWorks = await effects.echo(input);\
                    return checks;\
                 }",
            )]),
            echo_table(100),
            default_limits(),
        )
        .await
        .unwrap();
    let result = generation.invoke(&main, json!("original")).await.unwrap();
    assert_eq!(
        result,
        json!({
            "isFrozen": true,
            "protoIsNull": true,
            "assignThrew": true,
            "addThrew": true,
            "deleteThrew": true,
            "stillWorks": "original",
        })
    );
}

#[tokio::test(flavor = "current_thread")]
async fn layer_without_grant_cannot_see_or_call_effect() {
    let main = module_id("main");
    let table = echo_table(100);
    // No module capabilities configured at all.
    let isolate = QuickJsIsolate::new();
    let generation = isolate
        .load(
            stack(&[(
                "main",
                "export default async function main(input, effects) {\
                    const out = {\
                        hasEcho: \"echo\" in effects,\
                        typeofEcho: typeof effects.echo,\
                        keys: Object.keys(effects),\
                    };\
                    try { effects.echo(input); out.call = \"no-throw\"; }\
                    catch (e) { out.call = \"threw\"; }\
                    return out;\
                 }",
            )]),
            table.clone(),
            default_limits(),
        )
        .await
        .unwrap();
    let result = generation.invoke(&main, json!(1)).await.unwrap();
    assert_eq!(
        result,
        json!({
            "hasEcho": false,
            "typeofEcho": "undefined",
            "keys": [],
            "call": "threw",
        })
    );
    assert_eq!(table.call_count(), 0);
}

#[tokio::test(flavor = "current_thread")]
async fn grant_without_required_capability_is_denied_by_effect_table() {
    let main = module_id("main");
    let table = echo_table(100);
    // Grant present (so `echo` is visible) but the capability the
    // effect requires (`echo-cap`) is deliberately absent: every call
    // must be denied by EffectTable::call in Rust.
    let caps = CapabilitySet::empty().with_grant(clay_core::CapabilityGrant::new(
        EffectName::new("echo").unwrap(),
        json!(null),
    ));
    let isolate = QuickJsIsolate::new().with_module_capabilities(main.clone(), caps);
    let generation = isolate
        .load(
            stack(&[(
                "main",
                "export default async function main(input, effects) {\
                    try { return await effects.echo(input); }\
                    catch (e) { return { message: e.message }; }\
                 }",
            )]),
            table.clone(),
            default_limits(),
        )
        .await
        .unwrap();
    let result = generation.invoke(&main, json!(1)).await.unwrap();
    assert!(
        result["message"]
            .as_str()
            .unwrap()
            .contains("capability denied"),
        "got {result}"
    );
    assert_eq!(table.call_count(), 0);
}

#[tokio::test(flavor = "current_thread")]
async fn unregistered_effect_is_denied_by_effect_table() {
    let main = module_id("main");
    let isolate = QuickJsIsolate::new()
        .with_module_capabilities(main.clone(), grant("ghost", "ghost-cap", json!(null)));
    let generation = isolate
        .load(
            stack(&[(
                "main",
                "export default async function main(input, effects) {\
                    try { return await effects.ghost(input); }\
                    catch (e) { return { message: e.message }; }\
                 }",
            )]),
            echo_table(100),
            default_limits(),
        )
        .await
        .unwrap();
    let result = generation.invoke(&main, json!(1)).await.unwrap();
    assert!(
        result["message"]
            .as_str()
            .unwrap()
            .contains("unknown effect"),
        "got {result}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn second_layer_cannot_use_another_layers_effect_through_helper() {
    let helper_call_echo =
        "export async function callEcho(effects, input) { return await effects.echo(input); }";
    let a = module_id("a");
    let b = module_id("b");
    let isolate = QuickJsIsolate::new()
        .with_module_capabilities(a.clone(), echo_capabilities())
        .with_module_capabilities(b.clone(), CapabilitySet::empty());
    let generation = isolate
        .load(
            stack(&[
                (
                    "a",
                    "import { callEcho } from \"./helper\";\n\
                     export default async function main(input, effects) { return await callEcho(effects, input); }",
                ),
                (
                    "b",
                    "import { callEcho } from \"./helper\";\n\
                     export default async function main(input, effects) {\
                        try { return await callEcho(effects, input); }\
                        catch (e) { return { denied: e.message }; }\
                     }",
                ),
                ("helper", helper_call_echo),
            ]),
            echo_table(100),
            default_limits(),
        ).await
        .unwrap();

    // Layer `a` holds the grant: the helper can use it.
    assert_eq!(
        generation.invoke(&a, json!("via-a")).await.unwrap(),
        json!("via-a")
    );
    // Layer `b` (same generation) has no grant: its own effects object
    // offers no `echo`, so the same helper call fails.
    let denied = generation.invoke(&b, json!("via-b")).await.unwrap();
    assert!(
        denied["denied"]
            .as_str()
            .unwrap()
            .contains("not a function"),
        "got {denied}"
    );
}
