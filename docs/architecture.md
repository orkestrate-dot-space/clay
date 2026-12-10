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

## Phase 0 core types (`crates/clay-core`)

Implemented in Phase 0 (PLAN.md steps 0.1–0.5); no engine dependency.

### Identifiers and errors — `ids`, `error`

- `OverlayName` — validated path-like name (e.g. `format/compact-json`);
  rejects empty, `@`, `:`, `..`, leading/trailing `/`, and empty segments.
- `Version` — semver (wraps the `semver` crate).
- `ModuleId` — validated; rejects empty, `@`, `:` (plus path-like rules).
- `EffectName`, `CapabilityId` — validated single-token names.
- `BaseDigest` — SHA-256 hex digest of base content, computed once when a
  `Base` is constructed.
- `GenerationId(u64)` — loaded-generation identifier.
- One `clay_core::Error` enum (thiserror) grouped by area: **admission**
  (`AdmissionRejected`), **capability** (`CapabilityDenied`,
  `ConstraintMismatch`, `UnknownEffect`, `DuplicateEffect`), **budget**
  (`BudgetExhausted`), **schema** (`Schema`), **isolate** (`LoadFailed`,
  `InvokeFailed`, `ModuleNotFound`), **composition** (`StaleAdmission`,
  `DuplicateOverlayName`, `MissingTarget`, `ReplaceCollision`,
  `ExtendsUnsupported`, `InvalidManifest`, `DuplicateSlot`,
  `DuplicateModuleId`, `MissingReplacementModule`), plus identifier
  validation (`InvalidIdentifier`, `InvalidVersion`).

### Capabilities and effects — `capability`

- `CapabilityGrant { effect, constraint }` — an explicit grant for one
  effect under one exact constraint. No wildcards.
- `CapabilitySet` — held capability ids plus grants.
- `EffectSpec { name, required_capability, input_schema, output_schema,
  rollback }`, where `rollback` is `Idempotent | Compensating |
  NonRollbackable` (I5: declaring the class never undoes effects).
- `EffectHandler` — sync `Send + Sync + 'static` trait (closures
  implement it via a blanket impl).
- `EffectTable::call` checks on **every** call: effect registered →
  caller holds its capability → a grant for the effect exists →
  constraint exact-matches the grant → per-run budget not exhausted →
  run handler. Denied calls are neither counted nor logged. The table
  keeps a minimal in-memory call log for the current run (not a ring
  buffer); clones share the budget counter and log.

### Manifests and composition — `manifest`

- `Module { id, language: Language::Js, source }`; `Slot` — one base
  slot with its module, per-slot input/output schemas, per-slot grants,
  and budget ceiling.
- `Base` — immutable slots plus its `BaseDigest`; constructed once,
  never mutated.
- `OverlayManifest { name, version, replaces | extends (exactly one),
  required_capabilities, input_schema, output_schema, tests }` —
  validated at construction and on deserialization (missing name, or
  both/neither of `replaces`/`extends`, is rejected); round-trips
  through serde. `Overlay` = manifest + modules.
- `compose(base, ordered_overlays) -> Result<ModuleStack>` — pure, in
  explicit activation order; never mutates the base or the overlays.
  Implements `replaces` only: `extends` is rejected with
  `ExtendsUnsupported` ("extends not supported in v0.0.1"). Also rejects
  duplicate overlay names, missing target slots, and two overlays
  replacing the same slot (`ReplaceCollision`).

### Admission — `admission`

- `AdmissionReport { overlay, outcome, checks }` with
  `Vec<CheckResult { kind: Schema | Capability | Budget | Tests,
  outcome, reason }>`.
- `AdmittedOverlay` — private fields, `pub(crate)` constructor callable
  only by the admission pipeline, carrying the `BaseDigest` it was
  admitted against (`verify_base` rejects a stale base with
  `StaleAdmission`); accessors are read-only. Compile-fail doc-tests
  prove external code cannot construct one or activate a raw `Overlay`.

### Isolate backend — `isolate`, `mock`

- `Isolate::load(stack: Arc<ModuleStack>, effects: EffectTable, limits:
  ResourceLimits) -> Result<Arc<dyn Generation>>` — evaluates the whole
  stack before returning `Ok`; a failed load produces no handle.
- `Generation { id() -> GenerationId, invoke(entry, input) -> Value,
  inflight() -> usize }`; `ResourceLimits { memory_bytes, wall_time,
  max_effect_calls }`.
- `MockIsolate` (behind the `testing` feature, and in-crate tests) runs
  Rust closures that can only reach the injected `EffectTable`. Loading
  snapshots handlers per stack module; a module without a handler fails
  the load, leaving any existing generation untouched.
