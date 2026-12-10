# Clay

Clay is a runtime substrate for malleable agent-facing software. It provides a narrow, capability-checked effect kernel and capability-injected isolates (QuickJS/WASM) that run with zero ambient authority. Agents reshape a component's internals at runtime by submitting layered, named overlays, which are admitted (schema, capability, budget, tests) before activation and composed on top of an immutable base.

Clay is not an agent harness. The core is written in Rust.

**Status:** early design / pre-implementation.

See [AGENTS.md](AGENTS.md) for the core invariants and architecture.
