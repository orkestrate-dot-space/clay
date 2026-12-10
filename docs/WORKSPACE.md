# Workspace status

The workspace has been prepared for implementation: directory layout from [AGENTS.md](../AGENTS.md) created; placeholder crates `clay-isolate-quickjs`, `clay-isolate-wasm`, `clay-macros` added as empty workspace members; placeholder READMEs for `bindings/` and `examples/`; starter files `.gitignore`, `rust-toolchain.toml`, `.editorconfig`, `opencode.json`; docs stubs.

No substrate logic is implemented yet. The workspace is ready for implementation work.

## Check commands

```
cargo check --workspace
cargo fmt --all --check
cargo clippy --workspace --all-targets
```
