# Building a product on Clay

Start with a workflow that already works. Identify one decision that different users would reasonably make differently.

In [Codemode](https://github.com/orkestrate-dot-space/codemode), a user might want shorter results or different search terminology. Neither change requires replacing an MCP client or rewriting a tool registry.

| Design decision | Codemode source |
| --- | --- |
| Keep the external methods stable | [search and execute](https://github.com/orkestrate-dot-space/codemode/blob/main/src/mcp.rs) |
| Define replaceable decisions, schemas and ceilings | [discover, execute, policy, shape](https://github.com/orkestrate-dot-space/codemode/blob/main/src/base.rs) |
| Keep privileged operations in host handlers | [catalog, call, run_script](https://github.com/orkestrate-dot-space/codemode/blob/main/src/effects.rs) |
| Re-admit persisted Plugins in order | [state and runtime construction](https://github.com/orkestrate-dot-space/codemode/blob/main/src/state.rs) |

## Start smaller

The [Node example](../bindings/typescript/host/fixture.ts) needs just one Slot. The host owns a lookup service. The default title function can call it. The uppercase Plugin wraps the previous title function without acquiring the lookup grant. Start with this example if you want to change a live product from TypeScript.

For a Rust host, follow [the sandbox](../examples/sandbox/README.md). Define the base with `Slot::new` and `Base::new_named`, register handlers in an `EffectTable`, and construct a `Runtime` with a QuickJS backend and finite limits. Keep that runtime alive between calls.

## Install and recover

Use `Runtime::submit`, inspect the admission report and pass its token to `activate`. Persist a change only after activation succeeds. Keep the original packages and their order. On startup, submit and activate each again. Give operators a way to remove a broken package even when startup fails.

When several changes must land together, build an independent candidate with the whole stack before switching traffic. Preserve the backing services across reloads. Test behavior before installation, after installation and after removal, including mandatory host checks. See [host responsibilities](trust.md).
