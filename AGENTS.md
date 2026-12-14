# AGENTS.md

## Project

**Clay** is a runtime substrate for building malleable agent-facing software.

Components built on Clay (browser-use tools, sandboxes, memory systems, API gateways, skill stores, etc.) expose stable outer interfaces while keeping their internal strategies, observation formats, policies, and procedures above a narrow capability-checked effect boundary. Agents can reshape those internals at runtime by submitting named overlays. The substrate enforces isolation, admission, and capability control.

Clay is **not** an agent harness. It is the library and conventions that make individual tools malleable.

## Core invariants (never violate these)

1. **Narrow effects only.** The only way code running inside an isolate may affect the outside world is by calling explicitly injected domain-specific effect primitives. No ambient `fs`, `net`, `env`, or process authority.
2. **Capability boundary.** Visibility of an effect or procedure does not grant authority to use it. Every effect call and every overlay installation is checked.
3. **Admission before activation.** No agent-submitted module runs until it has passed schema/type checks, capability checks, resource budgets, and any declared tests.
4. **Overlays are layered and named.** Modifications are independent, versioned layers on top of an immutable base. They compose explicitly. They do not mutate the base or each other in place.
5. **Rollback ≠ undo side effects.** Dropping an overlay restores previous definitions. External effects that already occurred are the responsibility of the effect implementation (idempotency, compensating actions, or explicit non-rollbackable marking).
6. **Real languages inside isolates.** Agents write ES2020 JavaScript or compile TypeScript before admission. Python and Wasm are future work. Clay does not impose a custom homoiconic dialect.
7. **One Rust core.** The substrate logic lives in Rust. Language bindings are thin. Do not reimplement core isolation, overlay, or admission logic in other languages.

## Architecture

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

## Repository layout (target)

```
clay/
├── crates/
│   ├── clay-core/          # Rust substrate (isolates, overlays, admission, effects)
│   ├── clay-isolate-quickjs/
│   ├── clay-isolate-wasm/
│   └── clay-macros/        # optional derive/helpers
├── bindings/
│   ├── typescript/         # Node host bridge + guest types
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

## Tech stack

- **Core:** Rust (2021 edition or later)
- **Primary isolate targets:** QuickJS, WASM (wasmtime)
- **Bindings:** TypeScript (Node and a Rust child process), Python planned
- **Schemas:** JSON Schema or a small Rust-native schema crate
- **Testing:** cargo test, plus isolate-level integration tests

## How agents should work in this repo

### Do

- Preserve the invariants above in every change.
- Keep the Rust core small and focused on isolation, overlay composition, admission, and effect injection.
- Put domain logic (browser actions, sandbox policies, etc.) in examples or in the component that uses Clay, never in `clay-core`.
- Write tests for admission paths, overlay composition, capability denial, and isolate isolation.
- Prefer explicit, readable code over clever abstractions in the core.
- When adding a new isolate backend, implement the existing isolate trait; do not fork core logic.
- Update `docs/` when you change public contracts or overlay format.

### Do not

- Add ambient authority to isolates.
- Allow overlays to mutate the base layer or other overlays in place.
- Reimplement substrate logic in TypeScript or Python.
- Introduce a custom language or homoiconic dialect for agent-written code.
- Bypass admission checks, even for “trusted” paths.
- Put secrets, credentials, or host filesystem access inside the effect injection surface unless the specific component’s threat model explicitly requires it and it is capability-gated.

## Building a component on Clay (reminder)

1. Depend on the Clay crate / package.
2. Define your domain effect trait and implement the real handlers (the only code with real authority).
3. Write base modules that will run inside the isolate; they receive the effects object.
4. Declare schemas, required capabilities, and tests in the component manifest.
5. Expose a stable outer interface (MCP tool, function, CLI, etc.) that asks the Clay runtime to load the current overlay stack and invoke the entry point.

Agents later submit named overlays that replace or extend modules. Clay handles admission and hot-swap.

## Overlay format (current)

An overlay is a named, versioned unit containing:

- One or more modules (source or compiled, depending on isolate)
- A manifest declaring:
  - `name` (e.g. `observation/product-jsonld`)
  - `replaces` or `extends`
  - required capabilities
  - input/output schemas
  - tests
- Optional migration notes

Overlays compose in explicit order on top of the immutable base.

## Testing expectations

- Unit tests for overlay composition and conflict detection.
- Integration tests that spin up an isolate, inject mock effects, load a base + overlay, and assert behavior.
- Negative tests: capability denial, schema rejection, resource limit enforcement, ambient authority attempts.
- Example components must have at least one working overlay scenario.

## Current status

v0.1.0 substrate capabilities implemented alongside the v0.0.1
`sandbox` example (file-backed CLI: `run` / `submit` / `activate` /
`drop` / `stack`, zero-trusted re-admission of persisted overlays on
every startup, one working overlay `format/compact-json`, one
rejected overlay `format/requires-exec`, binary-driven closed-loop
test):

- **A1 — async substrate:** executor-agnostic async traits in
  `clay-core` via `BoxFuture` (zero tokio in `clay-core`): async
  `EffectHandler` (sync closures still adapt), async
  `Isolate::load` / `Generation::invoke`, async `EffectTable::call`
  and `Runtime` (`submit` / `activate` / `drop` / `invoke`, all
  `&self`, no lock held across an `.await`; invocations pin their
  generation, so re-entrant invoke from an effect handler is
  deadlock-free). The QuickJS generation holds a **pool** of
  instances (idle cap 32; busy generations spawn fresh instances and
  return/errored instances are recycled/dropped), so concurrent and
  re-entrant invokes on one generation run on separate instances.
- **A2 — `extends` stacking:** pure `compose` builds a per-slot
  chain (base → optional `replaces` → `extends`… in activation
  order), each layer with its own effective grants/budget and
  host-only VM name. Only an `extends` layer's slot module may
  `import prev from "clay:prev"`, running the previous layer under
  its own grants; base/`replaces`/helper imports are rejected, and
  `replaces` after `extends` is refused at activate.
- **A3 — declared sub-slots + cross-slot calls:** overlays may
  declare attenuated sub-slots (`declares_slots`: fresh id, shipped
  initial module becoming the `Declared` layer, grants an exact
  subset of a parent slot's grants, budget ≤ parent ceiling) that
  later overlays `replaces`/`extends` and `Runtime::invoke` serves
  directly; dropping the declarer removes the slot unless a
  dependent overlay blocks recomposition. Any layer may
  `import fn from "clay:slot/<slot>"` to call that slot's head layer
  under the head's own effects, with input/output schema validation
  at the boundary.
- **A4 — deterministic inspection:** `Runtime::inspect()` /
  `inspect_json()` return a `RuntimeSnapshot` (base name/version/
  digest, serving generation, active overlays in activation order,
  every base/declared slot with parent, schemas, sorted grants,
  head budget, and full layer chain with VM names/origins) plus a
  bounded (64, oldest dropped) admission history recording admitted
  **and** rejected `submit` calls with their check reasons —
  tokens stripped, ordering canonicalized (`BTreeMap`, sorted
  grants), so `inspect_json()` is byte-stable for identical
  histories. See `docs/architecture.md` / `docs/overlays.md`.

Retained from v0.0.1: the admission pipeline (schema → capability →
budget → declared tests, minting the unforgeable `AdmittedOverlay`
bound to a base digest; `Runtime::submit` admits against the active
stack), exact-match capability/budget checks, negative tests at each
boundary, and transactional hot-swap (a failed load leaves the
previous generation serving). The TypeScript preview lives in bindings/typescript. Python and Wasm are placeholders.

**I6 staging:** isolate code is ordinary ES2020 JavaScript (ES modules)
running in QuickJS. TypeScript is authored/type-checked/stripped
outside the isolate; WASM and Python are later backends behind the
same `Isolate` trait.

Build/test (plus npm ci and npm test in bindings/typescript for the Node bridge):

```
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all --check
```

The architecture and invariants in this file are authoritative.

## Questions an agent should ask before large changes

- Does this preserve the narrow-effect and capability invariants?
- Does this make overlay composition or upstream updates harder?
- Is this logic that belongs in `clay-core` or in a component/example?
- Can this be tested with a mock isolate and mock effects?
