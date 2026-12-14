# Architecture

[AGENTS.md](../AGENTS.md) is authoritative. This file describes the
v0.1.0 substrate as implemented: **A1** async traits + a re-entrant
QuickJS generation pool, **A2** `extends` stacking via `clay:prev`,
**A3** capability-safe `clay:slot/<id>` cross-slot calls and
overlay-declared attenuated sub-slots, and **A4** deterministic
`Runtime::inspect()` / `inspect_json()` — alongside the v0.0.1
`sandbox` example, which remains the reference component.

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
│  - QuickJS                                              │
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

## Repository layout

```
clay/
├── crates/
│   ├── clay-core/          # Rust substrate (isolates, overlays, admission, effects)
│   ├── clay-isolate-quickjs/
│   ├── clay-isolate-wasm/  # placeholder, not yet implemented
│   └── clay-macros/        # optional derive/helpers
├── bindings/               # TypeScript host bridge and guest types, Python placeholder
├── examples/
│   └── sandbox/            # reference code-execution component (v0.0.1)
├── docs/
│   ├── architecture.md
│   ├── writing-a-component.md
│   └── overlays.md
├── AGENTS.md
├── Cargo.toml
└── README.md
```

## Core invariants

See [AGENTS.md](../AGENTS.md) for the full text: (1) narrow effects
only, (2) capability boundary, (3) admission before activation,
(4) overlays are layered and named, (5) rollback ≠ undo side
effects, (6) real languages inside isolates, (7) one Rust core.

## Core types (`crates/clay-core`)

### Identifiers and errors — `ids`, `error`

- `OverlayName`, `ModuleId` — validated path-like names (e.g.
  `format/compact-json`); reject empty, `@`, `:`, whitespace,
  leading/trailing `/`, empty segments, and `.` / `..` segments.
- `Version` — semver (wraps the `semver` crate).
- `EffectName`, `CapabilityId` — validated single-token names.
- `BaseDigest` — SHA-256 hex digest of base slot content, computed
  once when a `Base` is constructed (base identity, below, is not
  part of the digest).
- `GenerationId(u64)` — loaded-generation identifier; each isolate
  backend keeps its own counter starting at 0, minting
  `counter + 1` per successful load.
- One `clay_core::Error` enum (thiserror) grouped by area:
  **admission** (`AdmissionRejected`), **capability**
  (`CapabilityDenied`, `ConstraintMismatch`, `UnknownEffect`,
  `DuplicateEffect`), **budget** (`BudgetExhausted`), **schema**
  (`Schema`), **isolate** (`LoadFailed`, `InvokeFailed`,
  `ModuleNotFound`), **composition** (`StaleAdmission`,
  `DuplicateOverlayName`, `MissingTarget`, `ReplaceCollision`,
  `ReplaceAfterExtends`, `InvalidPrevImport`, `InvalidManifest`,
  `DuplicateSlot`, `DuplicateModuleId`, `MissingReplacementModule`,
  `OverlayNotActive`), plus identifier validation
  (`InvalidIdentifier`, `InvalidVersion`).

### Capabilities and effects — `capability` (async, A1)

- `CapabilityGrant { effect, constraint }` — an explicit grant for one
  effect under one exact constraint. No wildcards.
- `CapabilitySet` — held capability ids plus grants.
- `EffectSpec { name, required_capability, input_schema,
  output_schema, rollback }`, where `rollback` is `Idempotent |
  Compensating | NonRollbackable` (I5: declaring the class never
  undoes effects).
- `EffectHandler` is an **async** trait spelled with a boxed future
  (`fn call(&self, input) -> BoxFuture<'_, Result<Value>>`, dyn-
  compatible): sync closures adapt automatically via a blanket impl
  (`SyncEffectHandler` / `sync_effect_handler`), async closures via
  `AsyncEffectHandler` / `async_effect_handler`. A handler may await
  host resources — or re-enter `Runtime::invoke` — before resolving.
- `EffectTable::call` is `async` and checks on **every** call: effect
  registered → caller holds its capability → a grant for the effect
  exists → constraint exact-matches the grant → per-run budget not
  exhausted → run handler (`await`ed, no lock held across it). Denied
  calls are neither counted nor logged; the table keeps a minimal
  in-memory call log for the current run. Clones share budget/log;
  `fork`/`fork_with_budget` mint fresh counters per generation and
  `mock_fork` stubs handlers to `null` with the same specs (used for
  declared admission tests).

`clay-core` is **100% executor-agnostic**: the async surface is
`BoxFuture` only, there is no `tokio` (or any executor) dependency,
and hosts drive the futures on their own runtime. (The
`clay-isolate-quickjs` crate may use tokio internally; it is never
in `clay-core`.) A std-only `block_on` exists for tests behind the
`testing` feature.

### Manifests and composition — `manifest` (stacking, A2; sub-slots, A3)

- `Module { id, language: Language::Js, source }`; `Slot` — one base
  slot with its module, per-slot input/output schemas, per-slot
  grants, and budget ceiling.
- `Base` — immutable slots plus its `BaseDigest`. `Base::new(slots)`
  keeps the pre-v0.0.2 shape; `Base::new_named(name, version, slots)`
  additionally carries an inspection identity (`name()` /
  `version()`, else `None`) that is **not** in the digest.
- `OverlayManifest { name, version, replaces | extends (exactly one),
  required_capabilities, input_schema, output_schema, budget?,
  tests, declares_slots }` — validated at construction and on
  deserialization; round-trips through serde. `Overlay` = manifest +
  modules. See [overlays.md](overlays.md).
- `compose(base, ordered_overlays) -> Result<ModuleStack>` — pure, in
  explicit activation order; never mutates the base or the overlays.
  Each slot is an explicit **layer chain**: base → optional
  `replaces` → zero or more `extends` in activation order (A2).
  Every `SlotLayer` carries its own effective grants (slot grants ∩
  the layer overlay's declared grants, exact matches) and budget
  (slot ceiling lowered by a declared overlay budget), plus a unique
  host-only VM name (`clay:base/<slot>`,
  `clay:layer/<overlay>@<version>/<slot>`) that guest code cannot
  import. Non-slot modules ship as `HelperLayer`s carrying their
  overlay's effective grants for the targeted slot. A second
  `replaces` on one slot is `ReplaceCollision`; a `replaces` after
  any `extends` is `ReplaceAfterExtends`.
- Overlay-declared sub-slots (A3): a manifest's `declares_slots`
  entries become new slot chains (initial `Declared` layer from the
  shipped initial module) that *later* overlays may target.
  Registration is sequential in activation order — and within one
  manifest, a later declaration may parent from an earlier one.
  `ModuleStack::slot_infos()` resolves every slot (base or declared)
  with its schemas, ceiling grants/budget, `parent_slot`, and
  `declared_by` declaring overlay. A flat guest-id view (`modules`,
  `layer_grants`, `layer_budgets`, head layer per slot) is kept for
  compatibility; the chains are authoritative.

### Admission — `admission`

- `AdmissionReport { overlay, outcome, checks }` with
  `Vec<CheckResult { kind: Schema | Capability | Budget | Tests,
  outcome, reason? }>` — checks after the first failure do not run.
  `Runtime::submit` admits against the **active** stack, so targets
  and declared sub-slot parents may name sub-slots declared by
  already-active overlays; the standalone `admit()` resolves against
  the base alone.
- `AdmittedOverlay` — private fields, `pub(crate)` constructor
  callable only by the admission pipeline, carrying the `BaseDigest`
  it was admitted against (`verify_base` rejects a stale base with
  `StaleAdmission`); accessors are read-only. Compile-fail doc-tests
  prove external code cannot construct one or activate a raw
  `Overlay`.
- Declared sub-slots are checked like base slots (fresh ids, initial
  module shipped, schemas compile with internal refs only) plus
  **attenuation** (I2): a non-empty-grants declaration must name an
  existing parent, every grant must exactly match a parent grant,
  and its budget must not exceed the parent ceiling. Details in
  [overlays.md](overlays.md).

### Isolate backend — `isolate`, `mock`, QuickJS (A1 pool)

- `Isolate` is an async, dyn-compatible trait (`BoxFuture`):
  `load(stack, effects, limits)` and
  `load_with_layer_capabilities(stack, effects, limits, per-layer
  sets keyed by layer VM name)` evaluate the whole stack before
  returning `Ok`; a failed load produces no handle.
  `Generation { id() -> GenerationId, invoke(entry, input) ->
  BoxFuture<Result<Value>>, inflight() -> usize }`;
  `ResourceLimits { memory_bytes, wall_time, max_effect_calls }`.
- `MockIsolate` (behind the `testing` feature, and in-crate tests)
  runs Rust closures — sync or async — that can only reach the
  injected `EffectTable`, with per-layer capability sets on the
  Runtime path. Loading snapshots handlers per stack module; a
  module without a handler fails the load.
- `clay-isolate-quickjs` (rquickjs, pinned): one fresh
  `AsyncRuntime` + `AsyncContext::custom` per instance, no ambient
  authority (no `std`/`os`/`fetch`/timers/`eval`/`Function`), and a
  resolver that serves only composed-stack modules plus the
  synthetic `clay:prev` / `clay:slot/<slot>` wrappers. Each layer
  gets its own null-prototype, frozen `effects` object of async JS
  functions bound to that layer's grants and constraint, so
  `await effects.<name>(...)` and `Promise.all([...])` run handler
  futures concurrently and errors reject at the `await`.
  A generation holds a **pool** of instances (idle cap 32): an
  invoke pops an idle instance or lazily builds a fresh one from the
  same immutable stack when all are busy, and returns it on success
  (errored/timed-out instances are dropped). Because every instance
  is its own QuickJS runtime, concurrent invokes run in parallel and
  an effect handler may re-enter the same generation — even the same
  `Runtime`, on a second slot — calling `Runtime::invoke` without
  deadlock (the nested call draws a second pooled instance).
  Transactional hot-swap is unchanged: a failed load yields no
  handle and leaves the previous generation serving, and an
  in-flight call finishes on the generation it pinned.

### Stacking: `extends` + `clay:prev` (A2)

An `extends` layer's slot module may
`import prev from "clay:prev"` — the only module allowed to: base
modules, `replaces` modules, helper modules, and a declared
sub-slot's initial module importing it are rejected
(`InvalidPrevImport` at admission/compose/load). The import binds,
per importing layer, to the **previous** layer's default export
running under the previous layer's own grants and budget — never the
extender's, and the extender never inherits the previous layer's
grants. Dropping a middle layer rebinds the next layer's `prev` to
the layer below it.

### Cross-slot calls: `clay:slot/<slot>` (A3)

Any slot or helper layer may `import fn from "clay:slot/<slot>"`,
bound to that slot's **head** layer (a missing slot fails the load).
The call validates input against the target slot's input schema,
runs the head layer under the **head's own** frozen effects (never
the caller's — authority does not leak across the slot boundary,
including nested and `Promise.all` calls), and validates the result
against the output schema. Declared sub-slots are callable this way
and directly via `Runtime::invoke`; wrong-shaped cross-slot values
fail with a schema error before/after the target runs accordingly.

Capability-subset rule (I2, enforced in the isolate resolver at
load): an importer may only import `clay:slot/<target>` if it holds
**every reachable grant** of `<target>` by exact `(effect,
constraint)` match. Reachable grants are the union of effective
grants across *all* layers in the target's chain — so a zero-grant
`extends` head on a privileged base still exposes the base grants
(reachable via `clay:prev`), and a grants-empty caller importing a
privileged slot fails to load with a capability-escalation error.
`[] ⊆ {exec}` (granted caller, grants-empty callee) and `[] ⊆ []`
(zero-grant declared sub-slot) pass. `clay:prev` imports are exempt:
they only ever bind the previous layer under that layer's own
grants.

Per-layer budgets: each layer's (and helper's) own budget from the
composed stack is enforced by the isolate backend on that layer's
own effect calls only (per-layer counter in QuickJS; layer-scoped
fork in the mock), under a generation-wide host ceiling of
`min(table budget, limits.max_effect_calls)`. A low-budget declared
sub-slot (e.g. budget 0) therefore never throttles unrelated slots;
exhausting a layer's own budget fails with the standard
`effect call budget exhausted (limit <N>)` error.

### Runtime + inspection — `runtime` (A4)

`Runtime` (all methods `&self`, async except inspection) is the only
path from a submitted overlay to running code: `submit` (admission,
against the active stack) → `activate` (transactional hot-swap) →
`invoke` (entry: a base slot or a declared sub-slot; generation and
validators pinned for the call), and `drop` back to previous
definitions (declaring-overlay drop removes its sub-slots unless a
still-active dependent blocks recomposition, in which case the drop
fails and the previous generation keeps serving). No lock guard is
held across an `.await`; `activate`/`drop` commit optimistically
under the active-stack lock only if the snapshot they loaded from is
still current.

- `inspect() -> RuntimeSnapshot` / `inspect_json() -> Result<String>`
  return a deterministic snapshot of the serving generation:
  `base_name` / `base_version` (identity, or `None`), `base_digest`,
  `generation`, `active_overlays: Vec<OverlayRef>` in activation
  order (name, version, target), `slots: BTreeMap<ModuleId,
  SlotSnapshot>` for every base and declared slot (`parent_slot` /
  `declared_by` when declared, canonical input/output schemas,
  sorted ceiling `grants`, head `effective_grants` + `budget`,
  `budget_ceiling`, and the full `layers` chain — kind, VM name,
  origin overlay/version, per-layer effective grants and budget),
  and `admissions`: the bounded recent `submit` history (cap
  `MAX_ADMISSION_HISTORY` = 64, oldest dropped, chronological),
  recording **both** admitted and rejected calls with their
  `CheckResult` reasons. Stored history entries have their
  `AdmittedOverlay` token stripped (`admitted: None`): inspection
  never hands out a usable activation token.
- Determinism: slots are a `BTreeMap`, grant vectors are sorted by
  (effect, canonical constraint), and JSON values are canonicalized
  with sorted object keys, so `inspect_json()` (compact) is
  byte-stable across repeated calls and across two runtimes driven
  through identical histories. Note the `generation` field reflects
  the backend's load counter, which counts every successful load —
  including throwaway declared-test loads at `submit` — so
  byte-stability is stated for identical histories, which include
  those loads.
