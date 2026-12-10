# Overlays

[AGENTS.md](../AGENTS.md) is authoritative.

## Overlay format (current)

From AGENTS.md, "Overlay format (current)":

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
