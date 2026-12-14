# Workspace map

| Path | Role |
| --- | --- |
| [clay-core](../crates/clay-core) | Executor-independent admission, composition, effect checks, inspection and generation lifecycle |
| [clay-isolate-quickjs](../crates/clay-isolate-quickjs) | QuickJS, asynchronous host calls, module loading, instance pool and limits |
| [TypeScript](../bindings/typescript) | Typed Plugin authoring and a Node host with a local Rust bridge |
| [Sandbox](../examples/sandbox) | Rust reference host with a file-backed CLI |
| [Codemode](https://github.com/orkestrate-dot-space/codemode) | Separate product and MCP integration |

The Python binding, Wasm backend and macros are placeholders. Workspace crate versions are independent of repository tags. See the [README](../README.md) for build and verification commands.
