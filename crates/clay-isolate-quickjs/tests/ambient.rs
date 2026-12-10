//! Ambient-authority negative suite (1.1): no host globals, no timers,
//! no filesystem/network imports, no guest `eval`/`Function`.

mod common;

use clay_core::{EffectTable, Error, Generation, Isolate};
use clay_isolate_quickjs::QuickJsIsolate;
use serde_json::json;

use common::{default_limits, module_id, stack};

fn load_main(source: &str) -> Result<std::sync::Arc<dyn Generation>, Error> {
    QuickJsIsolate::new().load(
        stack(&[("main", source)]),
        EffectTable::new(100),
        default_limits(),
    )
}

#[test]
fn ambient_globals_are_undefined() {
    let generation = load_main(
        "export default function main(input, effects) {\
            return {\
                require: typeof require,\
                fetch: typeof fetch,\
                setTimeout: typeof setTimeout,\
                setInterval: typeof setInterval,\
                eval: typeof eval,\
                Function: typeof Function,\
                std: typeof std,\
                os: typeof os,\
                process: typeof process,\
                console: typeof console,\
            };\
         }",
    )
    .unwrap();
    let result = generation.invoke(&module_id("main"), json!(null)).unwrap();
    for name in [
        "require",
        "fetch",
        "setTimeout",
        "setInterval",
        "eval",
        "Function",
        "std",
        "os",
        "process",
        "console",
    ] {
        assert_eq!(
            result[name], "undefined",
            "global {name} must be undefined, got {result}"
        );
    }
}

#[test]
fn eval_and_function_constructor_throw() {
    let generation = load_main(
        "export default function main(input, effects) {\
            const outcomes = [];\
            try { eval(\"1 + 1\"); outcomes.push(\"no-throw\"); } catch (e) { outcomes.push(\"threw\"); }\
            try { Function(\"return 1\")(); outcomes.push(\"no-throw\"); } catch (e) { outcomes.push(\"threw\"); }\
            try { require(\"fs\"); outcomes.push(\"no-throw\"); } catch (e) { outcomes.push(\"threw\"); }\
            return outcomes;\
         }",
    )
    .unwrap();
    assert_eq!(
        generation.invoke(&module_id("main"), json!(null)).unwrap(),
        json!(["threw", "threw", "threw"])
    );
}

#[test]
fn uncaught_eval_fails_invoke() {
    let generation =
        load_main("export default function main(input, effects) { return eval(\"1 + 1\"); }")
            .unwrap();
    let error = generation
        .invoke(&module_id("main"), json!(null))
        .unwrap_err();
    assert!(matches!(error, Error::InvokeFailed(_)), "got {error:?}");
}

#[test]
fn forbidden_import_specifiers_fail_load() {
    let cases: &[(&str, &str)] = &[
        ("fs", "import \"fs\";"),
        ("node:fs", "import \"node:fs\";"),
        ("node:path", "import { join } from \"node:path\";"),
        ("../x", "import \"../x\";"),
        ("./../x", "import \"./../x\";"),
        ("http specifier", "import \"http://example.com/x.js\";"),
        ("https specifier", "import \"https://example.com/x.js\";"),
        ("absolute path", "import \"/etc/passwd\";"),
        ("bare package", "import \"some-package\";"),
        ("missing relative", "import \"./missing\";"),
        ("typescript", "import \"./helper.ts\";"),
        ("clay:prev", "import prev from \"clay:prev\";"),
        (
            "data url",
            "import \"data:text/javascript,export default 1\";",
        ),
    ];
    for (label, import_line) in cases {
        let source = format!("{import_line}\nexport default function main() {{ return 1; }}");
        let result = load_main(&source);
        assert!(
            matches!(result, Err(Error::LoadFailed(_))),
            "case {label}: expected LoadFailed",
        );
    }
}

#[test]
fn dynamic_import_of_external_module_fails_load() {
    let result =
        load_main("await import(\"node:fs\");\nexport default function main() { return 1; }");
    assert!(
        matches!(result, Err(Error::LoadFailed(_))),
        "expected LoadFailed"
    );
}

#[test]
fn file_and_node_imports_fail_even_when_stack_has_similar_names() {
    // A stack module named `fs` may be imported by exact id, but the
    // `node:` scheme and relative escapes stay rejected.
    let generation = QuickJsIsolate::new()
        .load(
            stack(&[
                (
                    "main",
                    "import { x } from \"fs\";\n\
                     export default function main() { return x; }",
                ),
                ("fs", "export const x = \"stack-fs\";"),
            ]),
            EffectTable::new(100),
            default_limits(),
        )
        .unwrap();
    assert_eq!(
        generation.invoke(&module_id("main"), json!(null)).unwrap(),
        json!("stack-fs")
    );
}
