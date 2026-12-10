//! A1 async substrate proofs (2):
//! (a) JS `await`s an async `EffectHandler` whose future is pending
//!     until the host completes it;
//! (b) `Promise.all` runs multiple async effects concurrently;
//! (c) re-entrancy: an outer slot's host effect re-enters a second
//!     slot on the *same* `Runtime` (same generation) and completes
//!     without deadlocking — on a current-thread runtime, so the
//!     whole nested chain is driven by nested polling, no blocking.

mod common;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use clay_core::{
    async_effect_handler, Base, CapabilityGrant, CapabilityId, EffectName, EffectSpec, EffectTable,
    Isolate, Module, ResourceLimits, RollbackClass, Runtime, Slot,
};
use clay_isolate_quickjs::QuickJsIsolate;
use serde_json::{json, Value};

use common::{default_limits, grant, module_id, stack};

fn spec(name: &str, capability: &str) -> EffectSpec {
    EffectSpec::new(
        EffectName::new(name).unwrap(),
        CapabilityId::new(capability).unwrap(),
        json!(null),
        json!(null),
        RollbackClass::Idempotent,
    )
}

/// (a) The handler's future pends on a host `Notify`; the JS `await`
/// must not resolve until the host signals, then resolve with the
/// handler's value.
#[tokio::test(flavor = "current_thread")]
async fn js_awaits_pending_async_effect_handler() {
    let main = module_id("main");
    let notify = Arc::new(tokio::sync::Notify::new());
    let handler_notify = Arc::clone(&notify);

    let table = EffectTable::new(100);
    table
        .register(
            spec("echo", "echo-cap"),
            async_effect_handler(move |input: Value| {
                let notify = Arc::clone(&handler_notify);
                async move {
                    notify.notified().await;
                    Ok(json!({"echo": input}))
                }
            }),
        )
        .unwrap();

    let isolate = QuickJsIsolate::new()
        .with_module_capabilities(main.clone(), grant("echo", "echo-cap", json!(null)));
    let generation = isolate
        .load(
            stack(&[(
                "main",
                "export default async function main(input, effects) { return await effects.echo(input); }",
            )]),
            table,
            default_limits(),
        )
        .await
        .unwrap();

    let gen_in_task = Arc::clone(&generation);
    let main_in_task = main.clone();
    let call = tokio::spawn(async move { gen_in_task.invoke(&main_in_task, json!(7)).await });

    // Give the invoke every chance to (incorrectly) resolve early.
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!call.is_finished(), "invoke resolved while handler pending");

    notify.notify_one();
    let result = call.await.unwrap().unwrap();
    assert_eq!(result, json!({"echo": 7}));
}

/// (b) `Promise.all` over three 120 ms effects must overlap: peak
/// handler concurrency is 3 and wall time stays well under the
/// serial 360 ms.
#[tokio::test(flavor = "current_thread")]
async fn promise_all_runs_async_effects_concurrently() {
    let main = module_id("main");
    let current = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let cur = Arc::clone(&current);
    let pk = Arc::clone(&peak);

    let table = EffectTable::new(100);
    table
        .register(
            spec("delay", "delay-cap"),
            async_effect_handler(move |input: Value| {
                let cur = Arc::clone(&cur);
                let pk = Arc::clone(&pk);
                async move {
                    let now = cur.fetch_add(1, Ordering::SeqCst) + 1;
                    pk.fetch_max(now, Ordering::SeqCst);
                    let ms = input.as_u64().unwrap_or(0);
                    tokio::time::sleep(Duration::from_millis(ms)).await;
                    cur.fetch_sub(1, Ordering::SeqCst);
                    Ok(input)
                }
            }),
        )
        .unwrap();

    let isolate = QuickJsIsolate::new()
        .with_module_capabilities(main.clone(), grant("delay", "delay-cap", json!(null)));
    let generation = isolate
        .load(
            stack(&[(
                "main",
                "export default async function main(input, effects) {\
                     const results = await Promise.all([effects.delay(120), effects.delay(120), effects.delay(120)]);\
                     return results;\
                 }",
            )]),
            table,
            // Generous wall time: this test measures effect overlap,
            // not the deadline.
            ResourceLimits::new(64 * 1024 * 1024, Duration::from_secs(10), 100),
        )
        .await
        .unwrap();

    let started = Instant::now();
    let result = generation.invoke(&main, json!(null)).await.unwrap();
    let elapsed = started.elapsed();

    assert_eq!(result, json!([120, 120, 120]), "got {result}");
    assert_eq!(
        peak.load(Ordering::SeqCst),
        3,
        "effects did not run concurrently"
    );
    assert!(
        elapsed < Duration::from_millis(300),
        "Promise.all took {elapsed:?}; serial would be >= 360ms"
    );
    assert_eq!(current.load(Ordering::SeqCst), 0);
}

/// (c) Re-entrancy on one Runtime/generation: the outer slot awaits
/// the `reenter` host effect, whose handler invokes the inner slot
/// on the same Runtime. The inner invoke must draw a second pooled
/// instance (the outer instance is busy) and complete, letting the
/// outer call finish — with a hard timeout so a deadlock fails
/// loudly instead of hanging the suite.
#[tokio::test(flavor = "current_thread")]
async fn effect_handler_reenters_same_runtime_without_deadlock() {
    let outer = module_id("outer");
    let inner = module_id("inner");
    let input_schema = json!({
        "type": "object",
        "properties": {"name": {"type": "string"}},
        "required": ["name"],
        "additionalProperties": false
    });
    let output_schema = json!({"type": "string"});

    let outer_slot = Slot::new(
        outer.clone(),
        Module::js(
            outer.clone(),
            "export default async function main(input, effects) {\
                 const inner_result = await effects.reenter(null);\
                 return \"outer+\" + inner_result;\
             }",
        ),
        input_schema.clone(),
        output_schema.clone(),
        vec![CapabilityGrant::new(
            EffectName::new("reenter").unwrap(),
            json!(null),
        )],
        10,
    )
    .unwrap();
    let inner_slot = Slot::new(
        inner.clone(),
        Module::js(
            inner.clone(),
            "export default function main(input, effects) { return \"inner:\" + input.name; }",
        ),
        input_schema,
        output_schema,
        vec![],
        10,
    )
    .unwrap();
    let base = Base::new(vec![outer_slot, inner_slot]).unwrap();

    // The handler needs the Runtime, which needs the table holding
    // the handler: break the cycle with a OnceLock filled in after
    // construction.
    let runtime_cell: Arc<OnceLock<Arc<Runtime>>> = Arc::new(OnceLock::new());
    let handler_cell = Arc::clone(&runtime_cell);
    let inner_for_handler = inner.clone();

    let table = EffectTable::new(100);
    table
        .register(
            spec("reenter", "reenter-cap"),
            async_effect_handler(move |_input: Value| {
                let cell = Arc::clone(&handler_cell);
                let inner_id = inner_for_handler.clone();
                async move {
                    let runtime = cell.get().expect("runtime installed").clone();
                    runtime.invoke(&inner_id, json!({"name": "inner"})).await
                }
            }),
        )
        .unwrap();

    let isolate: Arc<dyn Isolate> = Arc::new(QuickJsIsolate::new());
    let runtime = Arc::new(
        Runtime::new(base, isolate, table, ResourceLimits::default())
            .await
            .unwrap(),
    );
    if runtime_cell.set(Arc::clone(&runtime)).is_err() {
        panic!("runtime cell already initialized");
    }

    let result = tokio::time::timeout(
        Duration::from_secs(5),
        runtime.invoke(&outer, json!({"name": "x"})),
    )
    .await
    .expect("re-entrant invoke deadlocked");
    assert_eq!(result.unwrap(), json!("outer+inner:inner"));

    // The generation is healthy afterwards on both slots.
    assert_eq!(
        runtime
            .invoke(&inner, json!({"name": "again"}))
            .await
            .unwrap(),
        json!("inner:again")
    );
}
