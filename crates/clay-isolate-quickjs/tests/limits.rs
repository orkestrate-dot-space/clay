//! Resource limits (1.3): wall time, memory, effect-call budget,
//! stack depth.

mod common;

use std::time::Instant;

use clay_core::{EffectTable, Error, Isolate};
use clay_isolate_quickjs::QuickJsIsolate;
use serde_json::json;

use common::{default_limits, echo_capabilities, echo_table, limits, module_id, stack};

#[tokio::test(flavor = "current_thread")]
async fn infinite_loop_is_stopped_by_wall_time_interrupt() {
    let isolate = QuickJsIsolate::new();
    let generation = isolate
        .load(
            stack(&[(
                "main",
                "export default function main(input, effects) { while (true) {} }",
            )]),
            EffectTable::new(100),
            limits(64 * 1024 * 1024, 150, 100),
        )
        .await
        .unwrap();
    let started = Instant::now();
    let error = generation
        .invoke(&module_id("main"), json!(null))
        .await
        .unwrap_err();
    assert!(matches!(error, Error::InvokeFailed(_)), "got {error:?}");
    assert!(error.to_string().contains("wall-time"), "got {error}");
    assert!(
        started.elapsed() < std::time::Duration::from_secs(10),
        "interrupt took too long: {:?}",
        started.elapsed()
    );
    assert_eq!(generation.inflight(), 0);
}

#[tokio::test(flavor = "current_thread")]
async fn infinite_loop_at_load_fails_load_with_wall_time() {
    let isolate = QuickJsIsolate::new();
    let result = isolate
        .load(
            stack(&[(
                "main",
                "while (true) {}\nexport default function main() { return 1; }",
            )]),
            EffectTable::new(100),
            limits(64 * 1024 * 1024, 150, 100),
        )
        .await;
    let message = match result {
        Err(error @ Error::LoadFailed(_)) => error.to_string(),
        Err(error) => panic!("expected LoadFailed, got {error:?}"),
        Ok(_) => panic!("expected LoadFailed, got a generation"),
    };
    assert!(message.contains("wall-time"), "got {message}");
}

#[tokio::test(flavor = "current_thread")]
async fn allocation_bomb_is_stopped_by_memory_limit() {
    let isolate = QuickJsIsolate::new();
    let generation = isolate
        .load(
            stack(&[
                (
                    "main",
                    "export default function main(input, effects) {\
                        const parts = [];\
                        let size = 0;\
                        while (size < 64 * 1024 * 1024) {\
                            const piece = \"x\".repeat(1024);\
                            parts.push(piece);\
                            size += piece.length;\
                        }\
                        return size;\
                     }",
                ),
                (
                    "ok",
                    "export default function main(input, effects) { return \"recovered\"; }",
                ),
            ]),
            EffectTable::new(100),
            limits(8 * 1024 * 1024, 5_000, 100),
        )
        .await
        .unwrap();
    let error = generation
        .invoke(&module_id("main"), json!(null))
        .await
        .unwrap_err();
    assert!(matches!(error, Error::InvokeFailed(_)), "got {error:?}");
    // The generation is not wedged: a benign entry still serves.
    assert_eq!(
        generation
            .invoke(&module_id("ok"), json!(null))
            .await
            .unwrap(),
        json!("recovered")
    );
}

#[tokio::test(flavor = "current_thread")]
async fn effect_call_budget_is_enforced_from_js() {
    let main = module_id("main");
    let table = echo_table(100);
    let isolate = QuickJsIsolate::new().with_module_capabilities(main.clone(), echo_capabilities());
    let generation = isolate
        .load(
            stack(&[(
                "main",
                "export default async function main(input, effects) {\
                    let count = 0;\
                    try {\
                        for (let i = 0; i < 5; i++) { await effects.echo(null); count += 1; }\
                    } catch (e) { return { count, message: e.message }; }\
                    return { count, message: \"\" };\
                 }",
            )]),
            table.clone(),
            limits(64 * 1024 * 1024, 1_000, 3),
        )
        .await
        .unwrap();
    let result = generation.invoke(&main, json!(null)).await.unwrap();
    assert_eq!(result["count"], json!(3), "got {result}");
    assert!(
        result["message"].as_str().unwrap().contains("budget"),
        "got {result}"
    );
    assert_eq!(table.call_count(), 3);
}

#[tokio::test(flavor = "current_thread")]
async fn effect_table_budget_is_also_enforced() {
    let main = module_id("main");
    let table = echo_table(2);
    let isolate = QuickJsIsolate::new().with_module_capabilities(main.clone(), echo_capabilities());
    let generation = isolate
        .load(
            stack(&[(
                "main",
                "export default async function main(input, effects) {\
                    let count = 0;\
                    try {\
                        for (let i = 0; i < 5; i++) { await effects.echo(null); count += 1; }\
                    } catch (e) { return { count, message: e.message }; }\
                    return { count, message: \"\" };\
                 }",
            )]),
            table.clone(),
            default_limits(),
        )
        .await
        .unwrap();
    let result = generation.invoke(&main, json!(null)).await.unwrap();
    assert_eq!(result["count"], json!(2), "got {result}");
    assert!(
        result["message"].as_str().unwrap().contains("budget"),
        "got {result}"
    );
    assert_eq!(table.call_count(), 2);
}

#[tokio::test(flavor = "current_thread")]
async fn effect_budget_is_per_invoke() {
    let main = module_id("main");
    let isolate = QuickJsIsolate::new().with_module_capabilities(main.clone(), echo_capabilities());
    let generation = isolate
        .load(
            stack(&[(
                "main",
                "export default async function main(input, effects) {\
                    await effects.echo(null); await effects.echo(null); return \"ok\";\
                 }",
            )]),
            echo_table(100),
            limits(64 * 1024 * 1024, 1_000, 2),
        )
        .await
        .unwrap();
    assert_eq!(
        generation.invoke(&main, json!(null)).await.unwrap(),
        json!("ok")
    );
    assert_eq!(
        generation.invoke(&main, json!(null)).await.unwrap(),
        json!("ok")
    );
}

#[tokio::test(flavor = "current_thread")]
async fn deep_recursion_is_a_catchable_error_not_a_crash() {
    let isolate = QuickJsIsolate::new();
    let generation = isolate
        .load(
            stack(&[(
                "main",
                "function dive(n) { return dive(n + 1) + 1; }\n\
                 export default function main(input, effects) { return dive(0); }",
            )]),
            EffectTable::new(100),
            default_limits(),
        )
        .await
        .unwrap();
    let error = generation
        .invoke(&module_id("main"), json!(null))
        .await
        .unwrap_err();
    assert!(matches!(error, Error::InvokeFailed(_)), "got {error:?}");
    assert_eq!(generation.inflight(), 0);
}
