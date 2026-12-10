# Overlays

[AGENTS.md](../AGENTS.md) is authoritative.

An overlay is a named, versioned unit containing one or more modules
and a manifest. Overlays compose in explicit order on top of an
immutable base; they never mutate the base or each other (I4). An
`Overlay` value is inert data — it cannot run until admission mints an
`AdmittedOverlay` from it and a `Runtime` activates that token (I3).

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
  - **v0.0.1: `replaces` only.** `extends` is parsed and kept in the
    manifest format, but `submit` rejects an `extends` overlay with
    "extends not supported in v0.0.1" (it fails the schema check).
    `clay:prev` wiring comes later.
- `required_capabilities` — the effect grants this overlay requires,
  each `{effect, constraint}` (there are no wildcards).
- `input_schema` / `output_schema` — JSON Schemas for the replaced slot.
- `budget` (optional) — requested per-invocation effect-call budget
  for the replaced slot. Omitted means the slot's own budget ceiling.
- `tests` — module ids of declared tests shipped in this overlay's
  modules (see "Declared tests").

The overlay's modules must include a replacement module whose id is the
`replaces` slot. Additional helper (and test) modules are allowed and
are served only from the composed stack.

## Admission

`admit(base, isolate, effects, limits, overlay)` — and
`Runtime::submit(overlay)`, which uses the runtime's base, isolate,
registered effects, and limits — runs the checks in this order and
mints an `AdmittedOverlay` (bound to the base digest) **only if all
pass**. There is no bypass flag. Checks after the first failure do not
run; the returned `AdmissionReport` lists every check that ran, with a
readable reason for any failure, and carries the `AdmittedOverlay`
token only on admission.

1. **Schema** (2.1)
   - Both declared schemas must be well-formed JSON Schema documents
     (a boolean or an object; compiled with the `jsonschema` crate).
   - Only internal references are allowed: any `$ref`/`$dynamicRef`
     not starting with `#` is rejected. Nothing is ever fetched — the
     dependency is built with `default-features = false`, which
     forbids its `resolve-http`/`resolve-file` retrievers (I1).
   - Each declared schema must **exactly match** the target slot's
     schema (canonical JSON equality: equal JSON values, so object
     key order does not matter). A different output schema is a
     readable rejection, e.g. "overlay output_schema does not exactly
     match slot '…' output_schema".
2. **Capability** (2.2) — every entry of `required_capabilities` must
   match a grant for the target slot on `(effect, constraint)` by
   **exact equality**. There is no structured constraint subsumption
   in v0.0.1: the same effect with a different constraint is rejected,
   as is an effect the slot never granted.
3. **Budget** (2.2) — the requested budget (manifest `budget`, or the
   slot ceiling when omitted) must be ≤ the slot's budget ceiling.
4. **Declared tests** (2.3) — see below.

### Declared tests

Each entry in `tests` is the module id of a test module shipped in the
overlay's modules. Admission composes a throwaway stack (base + this
overlay), loads it through the normal isolate load path, and invokes
each test module with `null` input:

- a test that throws/errors, returns `false`, names a missing module,
  or a throwaway stack that fails to compose/load → the overlay is
  rejected;
- otherwise (including an overlay with **no** declared tests) the
  test check passes.

The throwaway generation never becomes current. `Runtime::submit`
runs declared tests with **mock effects**: a stubbed fork of the
registered table (same specs — names, required capabilities, schemas —
but handlers that return `null`), so no real effect handler runs
during admission. The free `admit()` function instead uses the
effects table its caller passes as-is; pass a table with mock handlers
to test against them.

## Effective grants and budgets at runtime

For each layer, the effective capability set is

```
slot grants ∩ overlay-declared grants ∩ registered effects
```

computed by exact `(effect, constraint)` equality, with each kept
grant's required capability id taken from the registered effect's
spec. `compose` records the first two terms per module on the
`ModuleStack`; the `Runtime` completes the intersection against its
registered `EffectTable` and passes the per-layer sets to the isolate
(`Isolate::load_with_layer_capabilities`). A module that calls an
effect its manifest did not declare is therefore denied at runtime —
in QuickJS its frozen per-layer `effects` object does not offer the
effect at all — even if the slot granted that effect. Base modules
(those no overlay replaced) keep their slot grants.

The generation-wide effect-call budget enforced at runtime is the
minimum of the registered table's budget, the runtime's
`max_effect_calls` limit, and every layer's effective budget (slot
ceilings lowered by declared overlay budgets). Each loaded generation
gets a forked table, so budgets do not leak across generations.

## Runtime lifecycle

`Runtime::new(base, isolate, effects, limits)` loads the base-only
generation (and compiles every slot schema up front).

- `submit(overlay) -> AdmissionReport` — admission only; nothing runs
  and the serving generation is unchanged. On success, take the token
  with `report.into_admitted()`.
- `activate(admitted) -> Result<()>` — consumes the token. Rejects a
  digest mismatch with `StaleAdmission` (the overlay was admitted
  against a different base). Otherwise recomposes base + active
  overlays + this one, loads a new generation, and swaps only on
  success: a `LoadFailed` activation leaves the previous generation
  serving and the stack unchanged.
- `drop(name) -> Result<()>` — recomposes without the named overlay
  and swaps the same way. Dropping a name that is not active is an
  `OverlayNotActive` error. Dropping restores previous definitions;
  **effects already performed are not undone** (I5) — idempotency,
  compensation, or non-rollbackable marking is the effect
  implementation's responsibility.
- `stack() -> Vec<OverlayName>` — active overlays in activation order.
- `invoke(entry, input) -> Result<Value>` — `entry` must be a base
  slot id. The current generation is pinned for the call (in-flight
  calls finish on the generation they started on, and invoking never
  blocks on a load/swap). Input is validated against the slot's input
  schema before the isolate is entered; output is validated against
  the output schema before it is returned — a wrong-shaped result is
  withheld with a schema error (effects already fired stand, I5).
