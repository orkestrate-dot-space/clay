# Clay

Clay lets a product ship with working defaults and lets its users change individual decisions as they work. A user or their agent can install a JavaScript **Plugin** to replace a function or wrap the previous one. The host stays in control of which operations are available.

[Codemode](https://github.com/orkestrate-dot-space/codemode) uses Clay for tool discovery, script execution, policy and result formatting. A team can teach search its own vocabulary while keeping the same MCP client, tool registry and upstream code.

**Engineering preview** · Rust runtime · QuickJS guest modules · [TypeScript authoring and Node host](bindings/typescript/README.md) · [MIT](LICENSE)

## Change a running product

From a checkout with stable Rust, Node 22+ and npm, run the [typed example](bindings/typescript/host/demo.ts).

```sh
cd bindings/typescript
npm ci --ignore-scripts
npm run demo
```

One process looks up a title through a host callback, installs a Plugin that changes how it displays the title, then removes it.

```text
Fix the build
FIX THE BUILD
Fix the build
```

The [Plugin](bindings/typescript/examples/plugins/title.ts) needs no direct access to the lookup service. It calls the previous layer through `clay:prev`. TypeScript compiles to ES2020 modules before admission. The [manifest and host](bindings/typescript/host/fixture.ts) define the contract.

For a Rust-only example, run the [sandbox walkthrough](examples/sandbox/README.md) from the repository root.

```sh
cargo build --locked -p sandbox-example
state=$(mktemp -d)
sandbox() { ./target/debug/sandbox-example --state-dir "$state" "$@"; }
sandbox run "echo hi"
sandbox submit examples/sandbox/overlays/format/compact-json
sandbox activate format/compact-json
sandbox run "echo hi"
sandbox drop format/compact-json
sandbox run "echo hi"
```

## Build a host

1. Choose a decision that users might want to change. Give it a named **Slot**, an input and output schema, a budget and a default implementation.
2. Keep access to files, services and credentials in narrow host **Effects**. Grant each Slot only the Effects it needs.
3. Pass proposed Plugins to `Runtime::submit`. The runtime checks contracts, capabilities, budgets and any Plugin-declared tests. Only admitted changes can activate.
4. Call `Runtime::invoke` through your existing interface. An in-flight invocation keeps its generation. A failed activation leaves the previous one serving.

Pin both Rust crates to the same release. v0.1.0 includes independent Slot versions, package digests, host-owned contract tests and compatibility reports.

```toml
[dependencies]
clay-core = { git = "https://github.com/orkestrate-dot-space/clay.git", tag = "v0.1.0" }
clay-isolate-quickjs = { git = "https://github.com/orkestrate-dot-space/clay.git", tag = "v0.1.0" }
```

## What to trust

Plugins execute inside QuickJS with an explicit module loader and injected Effects. The host chooses the boundaries and validates real operations. Admission cannot establish who authored a Plugin or whether its behavior meets your business rules. Removing a Plugin changes future behavior. It cannot undo a sent email.

Read the [host responsibilities](docs/trust.md), [product guide](docs/writing-a-component.md), [Plugin format](docs/overlays.md), [architecture](docs/architecture.md) and [compatibility guide and migration proposal](docs/compatibility.md). Python and Wasm support are future work.

## Verify locally

```sh
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace
(cd bindings/typescript && npm ci --ignore-scripts && npm test)
```

[CI workflow](.github/workflows/ci.yml) · [Tests for live changes](crates/clay-isolate-quickjs/tests/hot_swap.rs) · [Workspace map](docs/WORKSPACE.md)
