# Plugin format and lifecycle

See [Phase 1 compatibility](compatibility.md) for the optional manifest field `compatibility`, sub-slot `contract_version`, content digests and host tests.

[AGENTS.md](../AGENTS.md) is authoritative. This describes the
v0.1.0 Plugin format and lifecycle: async admission/invocation
(A1), `extends` stacking with `clay:prev` (A2) and
overlay-declared attenuated sub-slots with `clay:slot/<id>`
cross-slot calls (A3), and deterministic `Runtime::inspect()` (A4).

A Plugin (called `Overlay` in Rust) is a named, versioned unit containing one or more modules
and a manifest. Overlays compose in explicit order on top of an
immutable base; they never mutate the base or each other (I4). An
`Overlay` value is inert data — it cannot run until admission mints
an `AdmittedOverlay` from it and a `Runtime` activates that token
(I3). All `Runtime` lifecycle methods below are `async` and take
`&self`; `clay-core` stays executor-agnostic (boxed futures, no
tokio dependency) and the host drives them.

## Manifest format

```json
{
  "name": "format/compact-json",
  "version": "0.1.0",
  "replaces": "format",
  "required_capabilities": [
    {"effect": "echo", "constraint": {"prefix": "hi"}}
  ],
  "input_schema": {"type": "object"},
  "output_schema": {"type": "object"},
  "budget": 50,
  "tests": ["test/check"]
}
```

Fields:

- `name` — validated path-like overlay name (e.g. `format/compact-json`).
- `version` — semver.
- `replaces` **or** `extends` — exactly one must be set; a manifest
  with both or neither is invalid.
  - `replaces` — this overlay's slot module replaces the slot's
    current module. The base → replaces → extends… chain allows at
    most one `replaces` per slot, and a `replaces` may not follow an
    `extends` on the same slot (`ReplaceAfterExtends` at activate).
  - `extends` — this overlay's slot module is pushed on top of the
    slot's chain and may call the previous layer via `clay:prev`
    (see "Stacking with `clay:prev`").
- `required_capabilities` — the effect grants this overlay requires
  for its target slot layer, each `{effect, constraint}` (there are
  no wildcards). Each must exactly match a target-slot grant.
- `input_schema` / `output_schema` — JSON Schemas for the targeted
  slot (must exactly equal the slot's schemas; for a declared
  sub-slot target, the schemas that slot was declared with).
- `budget` (optional) — requested per-invocation effect-call budget
  for the targeted layer. Omitted means the slot's budget ceiling.
- `tests` — module ids of declared tests shipped in this overlay's
  modules (see "Declared tests").
- `declares_slots` (optional, default `[]`) — new sub-slots this
  overlay declares (see "Declared sub-slots"). Each entry is
  `{id, parent_slot?, input_schema, output_schema, grants?, budget}`
  where `grants` is a capability set
  (`{"capabilities": [...], "grants": [{"effect": ..., "constraint": ...}]}`;
  omit it, or leave `grants` empty, for a grants-empty declaration —
  required capability ids are re-derived from registered effect specs
  at load).

The overlay's modules must include a module whose id is the targeted
slot. Additional helper (and test) modules are allowed and are served
only from the composed stack. Helper modules never may import
`clay:prev`.

## Stacking with `clay:prev` (A2)

Every slot in the composed stack is a chain: base → optional
`replaces` → zero or more `extends` in activation order. An
`extends` layer's slot module is the **only** module allowed to use
the previous layer:

```js
import prev from "clay:prev";
export default async function main(input, effects) {
  const base = await prev(input);
  return base + " +wrapped";
}
```

`prev(input)` is a 1-argument async function bound to the previous
layer's default export, running under the **previous layer's own**
effective grants and budget. Grants never flow up or down the chain:
an extender that declares no capabilities cannot call effects the
base holds, and calling `prev` does not lend the extender the
previous layer's effects (and vice versa). Base modules, `replaces`
modules, helper modules, and a declared sub-slot's initial module
importing `clay:prev` are rejected at admission (schema check) and
again at compose/load (`InvalidPrevImport`). Dropping a middle layer
rebinds the layer above it: its `prev` binds to the layer below the
dropped one.

## Declared sub-slots + `clay:slot/<id>` calls (A3)

An overlay may declare new slots in `declares_slots` and must ship an
initial module for each declared `id`. That module becomes the
bottom (`Declared`) layer of a new chain, so later overlays can
`replaces` or `extends` the sub-slot exactly like a base slot, and
`Runtime::invoke` can invoke it directly (validated against its
declared schemas).

Attenuation (I2) — admission enforces, `compose` re-enforces:

- a declared `id` must be fresh (no base slot, no earlier declared
  slot, no duplicate within the manifest);
- non-empty `grants` require a `parent_slot` naming an existing
  base slot or an already-declared slot (an earlier entry in the
  same manifest counts); with `parent_slot: null`, `grants` must be
  empty;
- every declared grant must **exactly match** (`effect`,
  `constraint`) a grant of the parent — any escalation, including a
  same-effect/different-constraint request, is rejected;
- `budget` must not exceed the parent's budget ceiling (a
  parentless declaration's budget is its own ceiling);
- a slot may not be its own parent.

Any slot or helper layer may call another slot (base or declared)
without importing its module directly:

```js
import lint from "clay:slot/lint";
export default async function main(input, effects) {
  return await lint({text: input});   // validated in and out
}
```

`clay:slot/<slot>` binds to the target slot's **head** layer. The
call validates the argument against the target's input schema,
runs the head layer under the head's own frozen `effects` object
(never the caller's — a granted caller cannot leak authority into a
grants-empty callee, and nested/`Promise.all` calls keep each
target layer's effects), and validates the result against the
target's output schema. Importing a slot that does not exist in the
composed stack fails the load. Guest code cannot import a raw layer
by its internal VM name (`clay:base/…`, `clay:layer/…`).

Capability-subset rule (I2, enforced at load in the isolate
resolver): the importing layer must hold **every reachable grant**
of the target slot by exact `(effect, constraint)` match, or the
import is rejected as capability escalation and the load fails.
Reachable grants are the union across *all* layers in the target's
chain — a zero-grant `extends` head on a privileged base still
reaches the base grants via `clay:prev`, so a grants-empty caller
cannot import that slot either. A granted caller importing a
grants-empty callee (`[] ⊆ {exec}`) and a grants-empty caller
importing a grants-empty declared sub-slot (`[] ⊆ []`) are fine.
`clay:prev` is exempt (previous layer under its own grants).

Dropping the declaring overlay removes its sub-slots — unless a
still-active overlay targets (or parents from) one of them, in
which case recomposition fails, the drop is rejected, and the
previous generation and stack keep serving. Drop the dependent
overlay first.

## Admission

`admit(base, isolate, effects, limits, overlay)` — and
`Runtime::submit(overlay)`, which uses the runtime's base, isolate,
registered effects, and limits and admits against the **currently
active** stack (targets/parents may name sub-slots declared by
active overlays) — runs the checks in this order and mints an
`AdmittedOverlay` (bound to the base digest) **only if all pass**.
There is no bypass flag. Checks after the first failure do not
run; the returned `AdmissionReport` lists every check that ran,
with a readable reason for any failure, and carries the
`AdmittedOverlay` token only on admission.

1. **Schema** (2.1)
   - Both declared schemas must be well-formed JSON Schema documents
     (a boolean or an object; compiled with the `jsonschema` crate).
   - Only internal references are allowed: any `$ref`/`$dynamicRef`
     not starting with `#` is rejected. Nothing is ever fetched
     (I1).
   - Each declared schema must **exactly match** the target slot's
     schema (canonical JSON equality). A `clay:prev`-importing
     base/replaces/helper/initial-declared module also fails here.
   - Declared sub-slots: ids fresh, an initial module shipped for
     each, and both schemas compile (internal refs only).
2. **Capability** (2.2) — every entry of `required_capabilities` must
   match a grant for the target slot on `(effect, constraint)` by
   **exact equality** (no wildcards, no structured subsumption).
   Declared sub-slots: grants non-empty ⇒ existing parent, and every
   grant an exact subset of the parent's (escalation rejected).
3. **Budget** (2.2) — the requested budget (manifest `budget`, or
   the slot ceiling when omitted) must be ≤ the target's ceiling;
   a declared sub-slot's budget must be ≤ its parent's ceiling.
4. **Declared tests** (2.3) — see below.

### Declared tests

Each entry in `tests` is the module id of a test module shipped in
the overlay's modules. Admission composes a throwaway stack (base +
active overlays + this overlay), loads it through the normal
isolate load path, and invokes each test module with `null` input:

- a test that throws/errors, returns `false`, names a missing module,
  or a throwaway stack that fails to compose/load → the overlay is
  rejected;
- otherwise (including an overlay with **no** declared tests) the
  test check passes.

The throwaway generation never becomes current (but, on backends
with a load counter, it does consume a generation id — relevant to
`inspect()` byte-stability across identical histories, below).
`Runtime::submit` runs declared tests with **mock effects**: a
stubbed fork of the registered table (same specs, handlers return
`null`), so no real effect handler runs during admission. The free
`admit()` function instead uses the effects table its caller passes
as-is.

## Effective grants and budgets at runtime

For each **layer**, the effective capability set is

```
slot grants ∩ overlay-declared grants ∩ registered effects
```

computed by exact `(effect, constraint)` equality, with each kept
grant's required capability id taken from the registered effect's
spec. `compose` records per-layer grants/budgets on the
`ModuleStack` (this layer's values — a `clay:prev` call runs the
previous layer under *its* set, never the extender's); the
`Runtime` completes the intersection against its registered
`EffectTable` and passes the per-layer sets to the isolate keyed by
layer VM name (`Isolate::load_with_layer_capabilities`), so
nested/extended/cross-slot calls never mix effects up. A module
that calls an effect its layer did not declare is denied — in
QuickJS its frozen per-layer `effects` object does not offer the
effect at all — even if the slot granted that effect. Base (and
`Declared`) layers carry their slot's full grants.

Budgets are enforced per layer, not generation-wide minimums: the
generation-wide (host) ceiling is the minimum of the registered
table's budget and the runtime's `max_effect_calls` limit, and each
layer's (and helper's) own effective budget — slot ceilings lowered
by declared budgets, declared sub-slot budgets included — caps
only that layer's own effect calls (per-layer counter in QuickJS;
layer-scoped table fork in the mock). A declared sub-slot with
budget 0 or 2 therefore never throttles unrelated slots, and a
layer exhausting its own budget fails with the standard
`effect call budget exhausted (limit <N>)` error. Each loaded
generation gets a forked table, so budgets do not leak across
generations.

## Runtime lifecycle

`Runtime::new(base, isolate, effects, limits)` loads the base-only
generation (and compiles every slot schema up front).

- `submit(overlay) -> AdmissionReport` — admission only; nothing
  runs and the serving generation is unchanged. On success, take
  the token with `report.into_admitted()`. Every call, admitted or
  rejected, is recorded in the inspection history (see below).
- `activate(admitted) -> Result<()>` — consumes the token. Rejects
  a digest mismatch with `StaleAdmission`. Otherwise recomposes
  base + active overlays + this one, loads a new generation, and
  swaps only on success: a `LoadFailed` activation leaves the
  previous generation serving and the stack unchanged.
- `drop(name) -> Result<()>` — recomposes without the named overlay
  and swaps the same way. Dropping a name that is not active is an
  `OverlayNotActive` error; dropping a sub-slot's declarer while a
  dependent overlay is active fails composition and leaves the
  previous generation serving. Dropping restores previous
  definitions; **effects already performed are not undone** (I5).
- `stack() -> Vec<OverlayName>` — active overlays in activation
  order.
- `invoke(entry, input) -> Result<Value>` — `entry` must be a slot
  in the serving stack: a base slot or a sub-slot declared by an
  active overlay. The current generation is pinned for the call
  (in-flight calls finish on the generation they started on, and a
  re-entrant invoke from an effect handler is deadlock-free —
  QuickJS draws a second pooled instance). Input is validated
  against the slot's input schema before the isolate is entered;
  output is validated against the output schema before it is
  returned — a wrong-shaped result is withheld with a schema error
  (effects already fired stand, I5).
- `inspect() -> RuntimeSnapshot` /
  `inspect_json() -> Result<String>` — deterministic inspection
  (A4), described next.

## Inspection: `inspect()` / `inspect_json()` (A4)

```rust
let snapshot = runtime.inspect();
let json = runtime.inspect_json()?; // byte-stable for identical histories
```

`RuntimeSnapshot` (all types `Serialize`/`Deserialize`) exposes:

- `base_name: Option<String>` / `base_version: Option<Version>` —
  the identity given to `Base::new_named(name, version, slots)`, or
  `None` for `Base::new` / `Base::empty`;
- `base_digest` — the base's `BaseDigest`;
- `generation` — the serving generation's `GenerationId`;
- `active_overlays: Vec<OverlayRef>` — in activation order, each
  `{name, version, target}` (`target` is `Replaces(slot)` or
  `Extends(slot)`);
- `slots: BTreeMap<ModuleId, SlotSnapshot>` — every slot in the
  serving stack (base slots and overlay-declared sub-slots), each
  with `parent_slot` / `declared_by` when declared, canonical
  `input_schema` / `output_schema`, sorted ceiling `grants`,
  `budget_ceiling`, the head layer's sorted `effective_grants` and
  `budget`, and `layers`: the bottom-to-head chain of
  `{kind (base|declared|replaces|extends), vm_name, overlay
  (origin; None for base), version, effective_grants, budget}`;
  `activate()` / `drop()` are reflected here together with
  `active_overlays`, including sub-slots appearing on activate and
  disappearing when their declarer is dropped;
- `admissions: Vec<AdmissionReport>` — recent `submit` history,
  chronological, **capped at 64** (`MAX_ADMISSION_HISTORY`, oldest
  dropped), recording admitted **and** rejected calls with their
  `CheckResult {kind, outcome, reason}` entries. Recorded entries
  have the `AdmittedOverlay` token stripped (`admitted: None`):
  inspection must never leak a usable token — callers obtain tokens
  only from the `AdmissionReport` returned by their own `submit`.

Determinism: slots serialize from a `BTreeMap` (sorted keys), grant
vectors are sorted by (effect, canonical constraint) and
de-duplicated, and JSON values (schemas, constraints) are
canonicalized with recursively sorted object keys. Repeated
`inspect_json()` calls with no intervening change, and calls on two
runtimes driven through identical bases/histories, are
byte-identical. The one history-sensitive field is `generation`:
backend load counters count every successful load, including
throwaway declared-test loads during `submit`, so identical
histories must include the same submits/activations to match.
