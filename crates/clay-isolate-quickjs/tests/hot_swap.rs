//! Generation-based transactional hot-swap (1.4).

mod common;

use std::sync::Arc;

use clay_core::{CapabilityId, EffectName, EffectSpec, EffectTable, Error, Isolate, RollbackClass};
use clay_isolate_quickjs::QuickJsIsolate;
use serde_json::json;

use common::{default_limits, grant, module_id, stack};

#[tokio::test(flavor = "current_thread")]
async fn v1_to_v2_swap_changes_behavior_and_v1_stays_valid() {
    let isolate = QuickJsIsolate::new();
    let gen1 = isolate
        .load(
            stack(&[(
                "main",
                "export default function main(input, effects) { return \"v1\"; }",
            )]),
            EffectTable::new(100),
            default_limits(),
        )
        .await
        .unwrap();
    let gen2 = isolate
        .load(
            stack(&[(
                "main",
                "export default function main(input, effects) { return \"v2\"; }",
            )]),
            EffectTable::new(100),
            default_limits(),
        )
        .await
        .unwrap();
    assert_ne!(gen1.id(), gen2.id());
    assert_eq!(
        gen2.invoke(&module_id("main"), json!(null)).await.unwrap(),
        json!("v2")
    );
    // The old generation is untouched by the swap.
    assert_eq!(
        gen1.invoke(&module_id("main"), json!(null)).await.unwrap(),
        json!("v1")
    );
    assert_eq!(gen1.inflight(), 0);
    assert_eq!(gen2.inflight(), 0);
}

#[tokio::test(flavor = "current_thread")]
async fn failed_load_syntax_error_leaves_v1_serving() {
    let isolate = QuickJsIsolate::new();
    let gen1 = isolate
        .load(
            stack(&[(
                "main",
                "export default function main(input, effects) { return \"v1\"; }",
            )]),
            EffectTable::new(100),
            default_limits(),
        )
        .await
        .unwrap();
    let gen1_id = gen1.id();

    let result = isolate
        .load(
            stack(&[("main", "export default function main( { return 1; }")]),
            EffectTable::new(100),
            default_limits(),
        )
        .await;
    assert!(
        matches!(result, Err(Error::LoadFailed(_))),
        "expected LoadFailed"
    );

    assert_eq!(gen1.id(), gen1_id);
    assert_eq!(
        gen1.invoke(&module_id("main"), json!(null)).await.unwrap(),
        json!("v1")
    );
    assert_eq!(gen1.inflight(), 0);
}

#[tokio::test(flavor = "current_thread")]
async fn failed_load_unresolvable_import_leaves_v1_serving() {
    let isolate = QuickJsIsolate::new();
    let gen1 = isolate
        .load(
            stack(&[(
                "main",
                "export default function main(input, effects) { return \"v1\"; }",
            )]),
            EffectTable::new(100),
            default_limits(),
        )
        .await
        .unwrap();

    let result = isolate
        .load(
            stack(&[(
                "main",
                "import { x } from \"./ghost\";\n\
             export default function main(input, effects) { return x; }",
            )]),
            EffectTable::new(100),
            default_limits(),
        )
        .await;
    assert!(
        matches!(result, Err(Error::LoadFailed(_))),
        "expected LoadFailed"
    );
    assert_eq!(
        gen1.invoke(&module_id("main"), json!(null)).await.unwrap(),
        json!("v1")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mid_flight_call_finishes_on_v1_while_v2_loads() {
    let main = module_id("main");

    // Two-party async barrier handshake inside the v1 effect handler:
    // `entered` proves the call is in flight; `release` holds it there
    // while the test loads and invokes v2 on another worker thread.
    let entered = Arc::new(tokio::sync::Barrier::new(2));
    let release = Arc::new(tokio::sync::Barrier::new(2));
    let handler_entered = Arc::clone(&entered);
    let handler_release = Arc::clone(&release);

    let v1_table = EffectTable::new(100);
    v1_table
        .register(
            EffectSpec::new(
                EffectName::new("wait").unwrap(),
                CapabilityId::new("wait-cap").unwrap(),
                json!(null),
                json!(null),
                RollbackClass::Idempotent,
            ),
            clay_core::async_effect_handler(move |_input: serde_json::Value| {
                let handler_entered = Arc::clone(&handler_entered);
                let handler_release = Arc::clone(&handler_release);
                async move {
                    handler_entered.wait().await;
                    handler_release.wait().await;
                    Ok(json!("from-v1-effect"))
                }
            }),
        )
        .unwrap();

    let isolate = QuickJsIsolate::new()
        .with_module_capabilities(main.clone(), grant("wait", "wait-cap", json!(null)));
    let gen1 = isolate
        .load(
            stack(&[(
                "main",
                "export default function main(input, effects) { return effects.wait(null); }",
            )]),
            v1_table,
            default_limits(),
        )
        .await
        .unwrap();

    let gen1_in_task = Arc::clone(&gen1);
    let entry_in_task = main.clone();
    let call = tokio::spawn(async move { gen1_in_task.invoke(&entry_in_task, json!(null)).await });

    // Handler is inside the effect; the v1 call is genuinely in flight.
    entered.wait().await;
    assert_eq!(gen1.inflight(), 1);

    // v2 loads and serves while v1 is mid-flight.
    let gen2 = isolate
        .load(
            stack(&[(
                "main",
                "export default function main(input, effects) { return \"v2\"; }",
            )]),
            EffectTable::new(100),
            default_limits(),
        )
        .await
        .unwrap();
    assert_ne!(gen1.id(), gen2.id());
    assert_eq!(gen2.invoke(&main, json!(null)).await.unwrap(), json!("v2"));

    // Release the v1 handler: its result must be v1's effect result.
    release.wait().await;
    let v1_result = call.await.unwrap().unwrap();
    assert_eq!(v1_result, json!("from-v1-effect"));
    assert_eq!(gen1.inflight(), 0);
}
