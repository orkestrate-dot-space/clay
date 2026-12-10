# Clay Vocabulary

Public terms used in docs, CLI, MCP, and the site. Internal Rust code may use shorter or more precise names (such as `Overlay` and `Module`).

## Core

| Term | Meaning |
|---|---|
| **Plugin** | A versioned extension that is admitted and activated to change a product's behavior. The thing an agent or developer writes, installs, and drops. |
| **Effect** | A host-provided primitive a plugin may be granted (e.g. `catalog`, `call`, `run_script`). The only things a plugin can do. |
| **Capability** | The right to call a specific effect (with optional constraints). Declared by the plugin, checked at admission and on every call. |
| **Admission** | The check that must pass before a plugin becomes live: schema, capabilities, budgets, and declared tests. |
| **Slot** | A named place in a product's pipeline that plugins can target (e.g. `discover`, `execute`, `policy`, `shape`). Hosts ship default slots; plugins may also declare new attenuated slots (never widening authority) that other plugins can target. |
| **Isolate** | The sandbox in which untrusted code runs (QuickJS today). Zero ambient filesystem, network, env, or process authority. |
| **Host** | The product that registers effects, defines default slots, and exposes the outer interface (e.g. Codemode). |

## Composition

| Term | Meaning |
|---|---|
| **Extends** | A plugin wraps or adds to the previous plugin in the same slot. |
| **Replaces** | A plugin takes the entire slot; earlier plugins in that slot are no longer called. |
| **Generation** | A live, immutable snapshot of the base plus active plugins. Activating or dropping a plugin swaps in a new generation atomically while in-flight calls finish on the old one (external side effects are never undone). |
| **Base** | The product's immutable default implementation that ships with the host. Plugins layer on top of it without mutating it. |

## Product surface (Codemode)

| Term | Meaning |
|---|---|
| **search** | Outer tool that runs the `discover` slot. |
| **execute** | Outer tool that runs the agent's program through the pipeline. |
| **Script** | The throwaway program an agent writes and runs inside `execute`. |

## Distribution

| Term | Meaning |
|---|---|
| **Index** | A static JSON list of a product's starter plugins (and optionally community ones). |
| **Install** | Fetch a plugin (local path, GitHub, or index name), run admission, and activate it if it passes. |
| **Remove** | Deactivate an active plugin and swap in a new generation without it (internally `Runtime::drop` in Rust). |
| **Check** | Dry-run admission on a plugin directory without activating or persisting it. |

## What we do not say publicly

- Overlay
- Patch (as the public name for a plugin)
- Module (fine internally in Rust/JS; use **Plugin** publicly)

## Notes

- Plugins are per-product. A Codemode plugin is not a generic Clay plugin.
- Only the host can register new effects. Plugins cannot mint authority.
- Admission is the gate. An index is optional discovery.
