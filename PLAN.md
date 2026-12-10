# PLAN.md — Clay v0.0.1 implementation plan (reliability-first)

**AGENTS.md is authoritative.** If this plan conflicts with AGENTS.md, AGENTS.md wins; fix the plan.

Goal of v0.0.1: a solid substrate that products can be built and shipped on. Correctness of the **capability boundary**, **admission**, and **hot-swap** comes before completeness. Anything not required for a working, trustworthy end-to-end path is deferred.

Invariants are referenced as **I1–I7** (see AGENTS.md "Core invariants"):

| # | Invariant |
|---|---|
| I1 | Narrow effects only (no ambient fs/net/env/process) |
| I2 | Capability boundary (visibility ≠ authority; every call and every installation checked) |
| I3 | Admission before activation (schema/type, capability, resource budgets, any declared tests) |
| I4 | Overlays are layered, named, versioned; never mutate the base or each other |
| I5 | Rollback ≠ undo side effects |
| I6 | Real languages inside isolates, no custom dialect |
| I7 | One Rust core; bindings are thin |

**I6 in v0.0.1 (staging, not a waiver):** isolate code is ordinary ES2020 JavaScript (ES modules) running in QuickJS. TypeScript source is authored/type-checked/stripped outside the isolate. WASM and Python isolates are later backends behind the same `Isolate` trait.

## How to use this plan

- Work on **one phase per agent session**, in order. Finish a phase (all steps checked, phase exit true) before starting the next.
- Tick the checkbox of each step as it lands.
- Every step lists **Deliverables**, **Done when**, and **Invariants**. A step is done only when the three gates pass:
  `cargo test --workspace`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo fmt --all --check`.
- **Do not start deferred work** (see "Deferred"), even if it looks easy. If a step seems to need a deferred feature, stop and flag it.
- No bypass of admission, including for base modules, persisted overlays, or "trusted" sources (AGENTS.md "Do not").
- Domain logic (sandbox policy, command allowlists) lives in `examples/sandbox`, never in `clay-core`.
- No new dependency in `clay-core` without a one-line justification in the change. If a JSON Schema validator is added, it must not fetch external `$ref`s over http or file (I1).
- Update `docs/` in the same step when a public contract or the overlay format changes.

---

## v0.0.1 scope (must ship)

- **Rust core (`crates/clay-core`)**: `EffectTable` (capability check + basic budget check on every call), `OverlayManifest`, unforgeable `AdmittedOverlay` (private constructor, bound to the base digest), simple `compose`, and a `Runtime` facade with `submit` / `activate` / `drop` / `invoke`.
- **QuickJS isolate (`crates/clay-isolate-quickjs`)**: ES2020 modules resolved only from the composed stack, a frozen **per-layer** `effects` object, basic resource limits (memory, wall time/CPU, effect-call budget), and **transactional hot-swap**: a failed load leaves the previous generation serving, and in-flight calls finish on the generation they started on.
- **One example (`examples/sandbox`)**: effects `exec` / `get` / `put`, a file-backed CLI, one working overlay, one rejected overlay, and a closed-loop integration test that drives the CLI binary.
- **Negative tests**: ambient authority, capability denial, schema rejection, failed overlay load (locations listed per step below).
- **Gates**: the three cargo commands above pass for the whole workspace.

## Deferred to later versions

| Deferred | Why deferred | v0.0.1 does instead |
|---|---|---|
| Base upgrade / `Blocked` state / rollback snapshots | Adds lifecycle states and migration; not needed for one trustworthy overlay path | One fixed base per `Runtime`; `AdmittedOverlay` bound to its digest rejects stale activations |
| Rich `inspect()` / full attribution / ring buffer | Large surface; observability, not correctness | Minimal `stack()` listing active overlays; rejected `submit` returns its `AdmissionReport` to the caller |
| TypeScript binding | Thin wrapper (I7) over a runtime that must be correct first | Rust API only |
| MCP server | Outer-interface option, not substrate | CLI in `examples/sandbox` |
| WASM / Python isolates | Each needs its own ambient-authority analysis | QuickJS only; `clay-isolate-wasm` stays a placeholder |
| Structured constraint subsumption | Soundness-sensitive; general schema containment is hard | Exact-match constraints only (equality) |
| Browser-tool example | Second domain; one end-to-end example is enough | `examples/browser-tool` stays a placeholder |
| Advanced production hardening (concurrency stress, fuzzing, perf, audit) | Follows a correct baseline | Deterministic tests for every boundary and failure path above |

---

## Phase 0: Core types and traits + `MockIsolate` (`crates/clay-core`)

Goal: the substrate vocabulary, with no engine. Everything testable with mocks.

### 0.1 Identifiers and errors
- [ ] Deliverables: `OverlayName` (validated path-like, e.g. `format/compact-json`), `Version`, `ModuleId`, `EffectName`, `CapabilityId`, `BaseDigest` (SHA-256 of the base content), `GenerationId(u64)`. One `clay_core::Error` enum grouped by area: admission, capability, budget, schema, isolate (incl. `LoadFailed`), composition (incl. `StaleAdmission`).
- **Done when:** unit tests cover valid and invalid names/versions; each error area has a distinguishable variant.
- Invariants: I4.

### 0.2 Capabilities and the `EffectTable` with budget
- [ ] Deliverables: `CapabilitySet` (explicit list of grants `{ effect, constraint }`, no wildcards); `EffectSpec` (name, required capability, input/output schema, rollback class `Idempotent | Compensating | NonRollbackable`); `EffectHandler` trait (sync is fine for v0.0.1); `EffectTable::call` that on **every** call checks: effect registered → caller holds its capability → constraint exact-matches the grant → per-invocation budget not exhausted → run handler. Minimal in-memory call log for the current run (not a ring buffer).
- **Done when:** tests show (a) missing capability → denied, (b) constraint mismatch → denied, (c) call within budget succeeds and is logged, (d) 101st call with budget 100 → denied. **Negative test: capability denial (core).**
- Invariants: I1, I2, I5 (rollback class declared per effect).

### 0.3 `OverlayManifest` and simple `compose`
- [ ] Deliverables: `Module` (id, `Js` source); immutable `Base` (modules/slots, per-slot schemas, per-slot grants, budget ceiling, digest); `OverlayManifest` { `name`, `version`, `replaces` **or** `extends` (exactly one), `required_capabilities`, `input_schema`, `output_schema`, `tests` }, `Overlay` = manifest + modules. `compose(base, ordered_overlays) -> ModuleStack`, pure, in explicit activation order. `Extends` is parsed and kept in the manifest format (AGENTS.md overlay format), but v0.0.1 simple `compose` implements `Replaces` only and rejects `Extends` at `submit` with a clear "extends not supported in v0.0.1" error; record this in `docs/overlays.md`. `clay:prev` wiring comes later.
- **Done when:** manifest round-trips through serde; invalid manifests (missing name, both/neither replaces and extends) rejected; tests cover replace, duplicate overlay name, missing target, and unchanged base/overlay hashes after compose.
- Invariants: I4, I6.

### 0.4 `AdmittedOverlay` (private constructor, bound to base digest)
- [ ] Deliverables: `AdmissionReport { overlay, outcome, checks: Vec<CheckResult { kind: Schema | Capability | Budget | Tests, outcome }> }`; `AdmittedOverlay` with private fields and a private constructor callable only by the admission pipeline, carrying the `BaseDigest` it was admitted against; accessors read-only.
- **Done when:** a `compile_fail` doc-test shows outside code cannot construct `AdmittedOverlay` or activate a raw `Overlay`.
- Invariants: I3.

### 0.5 `Isolate` trait and `MockIsolate`
- [ ] Deliverables: `trait Isolate { fn load(&self, stack, effects, limits) -> Result<Generation>; }` and `trait Generation { fn id(&self) -> GenerationId; fn invoke(&self, entry, input) -> Result<Value>; fn inflight(&self) -> usize; }`. `load` evaluates the whole stack before returning `Ok`, so a failed load never yields a handle. `ResourceLimits { memory_bytes, wall_time, max_effect_calls }`. `MockIsolate` (test-only `testing` feature) runs Rust closures that can only reach the injected `EffectTable`.
- **Done when:** mock tests show (a) the outside world is reachable only via injected effects, (b) a generation held by an in-flight call keeps working after a new generation is loaded, (c) a failing `load` returns `Err` and the existing generation is untouched.
- Invariants: I1, I2, I6.

**Phase 0 exit:** `clay-core` builds with no engine dependency; `docs/architecture.md` lists the core types.

---

## Phase 1: QuickJS isolate with effect injection and transactional hot-swap (`crates/clay-isolate-quickjs`)

Goal: ordinary ES2020 JS with zero ambient authority, per-layer frozen effects, basic limits, and transactional generations.

### 1.1 Engine with no ambient authority
- [ ] Deliverables: a QuickJS binding (e.g. `rquickjs`, pinned; justify in the change). One runtime + context per generation. No `std`/`os` modules, no filesystem/network module loader, no `eval` of host code, no timers. Module resolver serves **only** modules in the composed stack and `clay:prev`; rejects bare specifiers, `node:`, `file:`, `http(s):`, absolute paths, `../`, `.ts`.
- **Done when:** `1 + 1` evaluates and an ES2020 module imports another stack module. **Negative tests: ambient authority** — `require`, `import "fs"`, `import "node:fs"`, `import "../x"`, `std`, `os`, `fetch`, `setTimeout`, `eval`, `Function("return 1")()` are undefined or throw.
- Invariants: I1, I6.

### 1.2 Frozen per-layer effects object
- [ ] Deliverables: each layer gets its **own** null-prototype, `Object.freeze`d `effects` object containing only that layer's effective grants. Entry signature `export default function main(input, effects)`. Every call routes through `EffectTable::call` (capability, constraint, budget). Values cross the boundary as JSON.
- **Done when:** JS calls a mock effect and gets the result; guest `effects.exec = ...` throws or has no effect; a layer without a grant cannot see or call that effect. **Negative test: capability denial (isolate)** — JS calling an ungranted effect gets a denial error, and a second layer cannot use another layer's effect.
- Invariants: I1, I2.

### 1.3 Basic resource limits
- [ ] Deliverables: memory limit, interrupt handler for wall-time/CPU deadline, effect-call budget enforced by the table.
- **Done when:** **negative tests: resource limits (AGENTS.md testing expectations)** — an infinite loop is stopped, an allocation bomb is stopped, the budget is enforced from JS.
- Invariants: I1, I3.

### 1.4 Generation-based transactional hot-swap
- [ ] Deliverables: `load` builds a new generation in a fresh context and returns it only if the full stack evaluated. The `Runtime` (Phase 2) swaps the current-generation pointer only on success; each invocation pins the generation it started on; an old generation is freed once its in-flight count reaches zero.
- **Done when:** tests show (a) v1 → v2 swap changes behavior for new calls, (b) a call in flight on v1 while v2 loads finishes with v1 behavior, (c) **negative test: failed overlay load (isolate)** — a stack with a syntax error or unresolvable import fails `load`, and v1 keeps serving new calls.
- Invariants: I4 (base untouched), I5 (a swap does not pretend to undo effects).

**Phase 1 exit:** `crates/clay-isolate-quickjs/tests/` covers load, per-layer effects, limits, mid-flight swap, and the ambient-authority suite.

---

## Phase 2: Admission pipeline + `Runtime` facade (`crates/clay-core`)

Goal: the only path from "agent submitted an overlay" to "it runs".

### 2.1 Schema check
- [ ] Deliverables: static check that the overlay's declared input/output schemas **exactly match** (canonical JSON equality) the schemas of the slot it targets, and that both schemas are well-formed and use only internal references. Runtime check: `invoke` input and output validated against the slot schema; invalid output is withheld (effects already fired are not undone).
- **Done when:** **negative tests: schema rejection** — an overlay declaring a different output schema is rejected at admission with a readable reason; a module returning a wrong-shaped value has it withheld at runtime; an external `$ref` is rejected without any fetch.
- Invariants: I1, I3.

### 2.2 Capability and budget check (exact-match constraints)
- [ ] Deliverables: the overlay's `required_capabilities` must each match a grant for its slot on `(effect, constraint)` by exact equality; requested budget ≤ slot ceiling. Runtime effective grants for a layer = slot grant ∩ overlay-declared ∩ registered effects.
- **Done when:** **negative tests: capability denial (admission)** — an overlay requesting an ungranted effect, or the same effect with a different constraint, is rejected; requesting a budget above the ceiling is rejected; a module calling an effect its manifest did not declare is denied at runtime.
- Invariants: I2, I3.

### 2.3 Declared tests and minting `AdmittedOverlay`
- [ ] Deliverables: run the manifest's declared `tests` in a throwaway generation with mock effects, through the normal load/invoke path. `admit(base, overlay) -> AdmissionReport` runs schema → capability → budget → tests, and mints `AdmittedOverlay` (bound to `base.digest`) only if all pass. No bypass flag.
- **Done when:** a failing declared test rejects the overlay; an overlay with no tests passes that check; passing overlays get `AdmittedOverlay`; the report lists every check.
- Invariants: I3.

### 2.4 `Runtime`: `submit` / `activate` / `drop` / `invoke`
- [ ] Deliverables: `submit(overlay) -> AdmissionReport`; `activate(AdmittedOverlay)` rejects a digest mismatch with `StaleAdmission`, recomposes, loads a new generation, and swaps only on load success; `drop(name)` recomposes without that overlay and swaps the same way (restores previous definitions; does not undo external effects); `stack()` lists active overlays in order; `invoke(entry, input)` runs on the current generation with slot-schema validation.
- **Done when:** end-to-end test on QuickJS: submit → admit → activate → invoke → drop → previous behavior returns; activation of an overlay admitted against a different base digest is rejected. **Negative test: failed overlay load (runtime)** — an admitted overlay whose module fails to load at activation leaves the previous generation serving and reports `LoadFailed`.
- Invariants: I3, I4, I5.

**Phase 2 exit:** `docs/overlays.md` documents the manifest format, exact-match schema/constraint rules, and admission order.

---

## Phase 3: Sandbox example + closed-loop test (`examples/sandbox`)

Goal: prove a real component can be built on Clay and driven end to end through its CLI.

### 3.1 Component and file-backed CLI
- [ ] Deliverables: add `examples/sandbox` to workspace members. Effects: `exec` (tightly scoped runner: structured `{ cmd, args }`, no shell, fixed command allowlist in the handler), `get` / `put` on a store. Base JS modules (`policy`, `format`). CLI with `run`, `submit <dir>`, `activate <name>`, `drop <name>`, `stack`, and `--state-dir`. The state dir holds the overlay stack and admission history; on startup the CLI rebuilds the runtime and **re-admits** every persisted active overlay through `submit` + `activate` (no trusted restore), failing loudly if re-admission fails.
- **Done when:** `cargo run -p sandbox-example -- run "echo hi"` works through the Clay runtime; a `submit` → `activate` sequence persists across separate CLI processes; a tampered persisted overlay is rejected on startup.
- Invariants: I1, I2, I3; domain logic stays out of `clay-core`.

### 3.2 Overlay scenarios
- [ ] Deliverables: one working overlay (e.g. `format/compact-json` replacing `format`) with manifest and tests; one rejected overlay (e.g. one that requires an ungranted `exec` capability or declares a different schema).
- **Done when:** tests show the working overlay changes `run` output after activation, and the rejected overlay is rejected at `submit` with the failing check named. (AGENTS.md: example components must have at least one working overlay scenario.)
- Invariants: I2, I3, I4.

### 3.3 Binary-driven closed-loop integration test
- [ ] Deliverables: an integration test using `std::process::Command` on the built CLI with a temp `--state-dir`: run → submit working overlay → activate → run shows new behavior → submit rejected overlay (non-zero exit, reason printed) → stack unchanged → drop → previous behavior returns. Include one ambient-authority overlay attempt and one failed-load overlay attempt, both leaving the stack unchanged.
- **Done when:** the test passes in `cargo test --workspace`.
- Invariants: I1, I2, I3, I4, I5.

**Phase 3 exit:** `examples/sandbox/README.md` documents the CLI and both overlay scenarios.

---

## v0.0.1 exit criteria

- [ ] **End-to-end path:** through the sandbox CLI binary, an agent can run → submit → admit → activate an overlay → run with new behavior → drop → previous behavior returns, and the stack persists across CLI processes via re-admission.
- [ ] **Capability boundary:** every effect call is checked by `EffectTable` (capability, exact-match constraint, budget); each layer sees only its own frozen effects.
- [ ] **Admission:** nothing runs without `AdmittedOverlay`; it cannot be constructed outside the pipeline and is rejected when its base digest is stale.
- [ ] **Hot-swap:** activation and drop are transactional; a failed load leaves the previous generation serving; in-flight calls finish on their generation.
- [ ] **Negative tests present and passing:** ambient authority (1.1, 3.3), capability denial (0.2, 1.2, 2.2), schema rejection (2.1, 3.2), failed overlay load (1.4, 2.4, 3.3), resource limits (1.3).
- [ ] `cargo test --workspace` passes.
- [ ] `cargo clippy --workspace --all-targets -- -D warnings` passes.
- [ ] `cargo fmt --all --check` passes.
- [ ] **No deferred item started:** no base upgrade/Blocked/rollback snapshots, rich `inspect()`/attribution/ring buffer, TS binding, MCP server, WASM/Python isolate, structured subsumption, or browser-tool work in the diff.

## Before starting any step, ask (from AGENTS.md)
- Does this preserve the narrow-effect and capability invariants?
- Does this make overlay composition or upstream updates harder?
- Does this belong in `clay-core` or in a component/example?
- Can this be tested with a mock isolate and mock effects?
