//! Basic evaluation: `1 + 1`, JSON round-trips, cross-module imports.

mod common;

use clay_core::{EffectTable, Error, Isolate};
use clay_isolate_quickjs::QuickJsIsolate;
use serde_json::json;

use common::{default_limits, module_id, stack};

#[test]
fn one_plus_one_evaluates() {
    let isolate = QuickJsIsolate::new();
    let generation = isolate
        .load(
            stack(&[(
                "main",
                "export default function main(input, effects) { return 1 + 1; }",
            )]),
            EffectTable::new(100),
            default_limits(),
        )
        .unwrap();
    assert_eq!(
        generation.invoke(&module_id("main"), json!(null)).unwrap(),
        json!(2)
    );
}

#[test]
fn input_and_output_round_trip_as_json() {
    let isolate = QuickJsIsolate::new();
    let generation = isolate
        .load(
            stack(&[(
                "main",
                "export default function main(input, effects) { return input; }",
            )]),
            EffectTable::new(100),
            default_limits(),
        )
        .unwrap();
    let value = json!({
        "s": "text",
        "n": 42,
        "f": 1.5,
        "b": true,
        "z": null,
        "arr": [1, "two", false],
        "obj": {"nested": [3]},
    });
    assert_eq!(
        generation
            .invoke(&module_id("main"), value.clone())
            .unwrap(),
        value
    );
}

#[test]
fn undefined_return_becomes_json_null() {
    let isolate = QuickJsIsolate::new();
    let generation = isolate
        .load(
            stack(&[("main", "export default function main(input, effects) {}")]),
            EffectTable::new(100),
            default_limits(),
        )
        .unwrap();
    assert_eq!(
        generation.invoke(&module_id("main"), json!(1)).unwrap(),
        json!(null)
    );
}

#[test]
fn cross_module_relative_import() {
    let isolate = QuickJsIsolate::new();
    let generation = isolate
        .load(
            stack(&[
                (
                    "main",
                    "import { greeting } from \"./helper\";\n\
                     export default function main(input, effects) { return greeting + input; }",
                ),
                ("helper", "export const greeting = \"hi \";"),
            ]),
            EffectTable::new(100),
            default_limits(),
        )
        .unwrap();
    assert_eq!(
        generation
            .invoke(&module_id("main"), json!("there"))
            .unwrap(),
        json!("hi there")
    );
}

#[test]
fn cross_module_exact_module_id_import() {
    let isolate = QuickJsIsolate::new();
    let generation = isolate
        .load(
            stack(&[
                (
                    "main",
                    "import helper from \"helper\";\n\
                     export default function main(input, effects) { return helper(input); }",
                ),
                (
                    "helper",
                    "export default function helper(input) { return input * 2; }",
                ),
            ]),
            EffectTable::new(100),
            default_limits(),
        )
        .unwrap();
    assert_eq!(
        generation.invoke(&module_id("main"), json!(21)).unwrap(),
        json!(42)
    );
}

#[test]
fn nested_relative_import_resolves_against_importer() {
    let isolate = QuickJsIsolate::new();
    let generation = isolate
        .load(
            stack(&[
                (
                    "obs/main",
                    "import { label } from \"./util\";\n\
                     export default function main(input, effects) { return label; }",
                ),
                ("obs/util", "export const label = \"nested-ok\";"),
            ]),
            EffectTable::new(100),
            default_limits(),
        )
        .unwrap();
    assert_eq!(
        generation
            .invoke(&module_id("obs/main"), json!(null))
            .unwrap(),
        json!("nested-ok")
    );
}

#[test]
fn unknown_entry_is_module_not_found() {
    let isolate = QuickJsIsolate::new();
    let generation = isolate
        .load(
            stack(&[("main", "export default function main() { return 1; }")]),
            EffectTable::new(100),
            default_limits(),
        )
        .unwrap();
    assert!(matches!(
        generation.invoke(&module_id("ghost"), json!(null)),
        Err(Error::ModuleNotFound(_))
    ));
}

#[test]
fn module_without_default_export_fails_invoke() {
    let isolate = QuickJsIsolate::new();
    let generation = isolate
        .load(
            stack(&[
                ("main", "export default function main() { return 1; }"),
                ("helper", "export const x = 1;"),
            ]),
            EffectTable::new(100),
            default_limits(),
        )
        .unwrap();
    let error = generation
        .invoke(&module_id("helper"), json!(null))
        .unwrap_err();
    assert!(matches!(error, Error::InvokeFailed(_)), "got {error:?}");
    assert!(
        error.to_string().contains("no default export"),
        "got {error}"
    );
}

#[test]
fn guest_throw_becomes_invoke_failed_with_message() {
    let isolate = QuickJsIsolate::new();
    let generation = isolate
        .load(
            stack(&[(
                "main",
                "export default function main() { throw new Error(\"boom\"); }",
            )]),
            EffectTable::new(100),
            default_limits(),
        )
        .unwrap();
    let error = generation
        .invoke(&module_id("main"), json!(null))
        .unwrap_err();
    assert!(matches!(error, Error::InvokeFailed(_)), "got {error:?}");
    assert!(error.to_string().contains("boom"), "got {error}");
    assert_eq!(generation.inflight(), 0);
}

#[test]
fn async_entry_returning_promise_is_rejected() {
    let isolate = QuickJsIsolate::new();
    let generation = isolate
        .load(
            stack(&[("main", "export default async function main() { return 1; }")]),
            EffectTable::new(100),
            default_limits(),
        )
        .unwrap();
    let error = generation
        .invoke(&module_id("main"), json!(null))
        .unwrap_err();
    assert!(error.to_string().contains("promise"), "got {error}");
}
