# Writing a component

[AGENTS.md](../AGENTS.md) is authoritative.

## Steps

From AGENTS.md, "Building a component on Clay (reminder)":

1. Depend on the Clay crate / package.
2. Define your domain effect trait and implement the real handlers (the only code with real authority).
3. Write base modules that will run inside the isolate; they receive the effects object.
4. Declare schemas, required capabilities, and tests in the component manifest.
5. Expose a stable outer interface (MCP tool, function, CLI, etc.) that asks the Clay runtime to load the current overlay stack and invoke the entry point.

Agents later submit named overlays that replace or extend modules. Clay handles admission and hot-swap.

`examples/browser-tool` and `examples/sandbox` are the planned reference components (placeholders).
