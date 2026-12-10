# Architecture

[AGENTS.md](../AGENTS.md) is authoritative; this file will expand as implementation begins.

## Layers

```
┌─────────────────────────────────────────────────────────┐
│  Agent (frontier model)                                 │
│  - inspects overlay stack, traces, schemas              │
│  - writes real code + tests                             │
│  - proposes named overlays                              │
└──────────────────────────┬──────────────────────────────┘
                           │
┌──────────────────────────▼──────────────────────────────┐
│  Admission & Composition                                │
│  - schema / type check                                  │
│  - capability & budget check                            │
│  - test execution                                       │
│  - overlay composition                                  │
└──────────────────────────┬──────────────────────────────┘
                           │
┌──────────────────────────▼──────────────────────────────┐
│  Isolate Runtime                                        │
│  - QuickJS / V8 / WASM                                  │
│  - zero ambient authority                               │
│  - injected effects object only                         │
│  - hot-swap of module stack                             │
└──────────────────────────┬──────────────────────────────┘
                           │
┌──────────────────────────▼──────────────────────────────┐
│  Narrow Effect Kernel                                   │
│  - domain primitives (navigate, exec, put, forward…)    │
│  - logged, budgeted, capability-checked                 │
└─────────────────────────────────────────────────────────┘
```

## Target repository layout

```
clay/
├── crates/
│   ├── clay-core/          # Rust substrate (isolates, overlays, admission, effects)
│   ├── clay-isolate-quickjs/
│   ├── clay-isolate-wasm/
│   └── clay-macros/        # optional derive/helpers
├── bindings/
│   ├── typescript/         # N-API or WASM bindings + types
│   └── python/             # PyO3 or WASM bindings
├── examples/
│   ├── browser-tool/       # reference browser-use component
│   └── sandbox/            # reference code-execution component
├── docs/
│   ├── architecture.md
│   ├── writing-a-component.md
│   └── overlays.md
├── AGENTS.md
├── Cargo.toml
└── README.md
```

## Core invariants

See [AGENTS.md](../AGENTS.md) for the full text:

1. **Narrow effects only**
2. **Capability boundary**
3. **Admission before activation**
4. **Overlays are layered and named**
5. **Rollback ≠ undo side effects**
6. **Real languages inside isolates**
7. **One Rust core**
