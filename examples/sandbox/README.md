# Sandbox example (`sandbox-example`)

Reference code-execution component built on Clay: a file-backed CLI
that runs commands through a Clay `Runtime`, and lets named overlays
reshape its behavior at runtime — through admission, never around
it. See [AGENTS.md](../../AGENTS.md) for the substrate invariants
this component demonstrates, and [PLAN.md](../../PLAN.md) Phase 3
for the step definitions.

## Build and run

```sh
cargo run -p sandbox-example -- --state-dir /tmp/clay-smoke run "echo hi"
```

With no `--state-dir`, state lives in `./.clay-sandbox`. Put the flag
before (or after) the subcommand: `--state-dir <path>` or
`--state-dir=<path>`.

## CLI

| Command | What it does |
|---|---|
| `run <cmd...>` | Execute through the `policy` + `format` slots; prints one JSON line. Accepts one quoted string (`run "echo hi"`) or separate tokens (`run echo hi`). |
| `submit <dir>` | Load an overlay directory, run admission (`submit`), print every check. Admitted overlays are persisted; rejected ones exit non-zero with the failing check and reason. |
| `activate <name>` | Re-admit a persisted overlay in this process and activate it transactionally. |
| `drop <name>` | Drop an active overlay; previous definitions return (effects already performed are not undone). |
| `stack` | List active overlays in activation order, one per line (`(base only)` when empty). |

Example base output for `run "echo hi"`:

```json
{"exit_code":0,"ok":true,"stdout":"hi\n","stderr":"","summary":"exit=0 stdout=\"hi\\n\""}
```

`run` exits 0 when the command was executed and formatted, even if
the command itself exited non-zero (`ok`/`exit_code` carry that). It
exits non-zero for policy/format failures (e.g. a command outside
the allowlist).

## Effects and base slots

Domain logic lives here, not in `clay-core`. The component registers
three effects; every call still passes the Clay capability /
exact-match-constraint / budget checks before a handler runs.

- **`exec`** (`NonRollbackable`): structured `{cmd, args}` only — no
  shell. `std::process::Command::new` with `env_clear()` plus a
  minimal safe `PATH` (`/usr/local/bin:/usr/bin:/bin`), stdin closed.
  The handler enforces a fixed allowlist: `echo`, `ls`, `printf`,
  `true`, `false`. Anything else is refused before a process spawns.
  The matching slot grant constraint is exactly
  `{"allowlist":["echo","ls","printf","true","false"]}`.
- **`get` / `put`** (`Idempotent` / `Compensating`): a key-value
  store persisted as `kv.json` in the state dir (loaded at startup,
  written through on each `put`). Values are arbitrary JSON.
  `policy` records `last_cmd` and `last_exit_code` on every run.

Base slots (`src/base.rs`):

- **`policy`** — granted `exec` (allowlist constraint) + `get`/`put`.
  Validates `{cmd, args?}`, records, calls `effects.exec(...)`, and
  returns the raw result
  (`{stdout, stderr, exit_code, success}` — a closed schema).
- **`format`** — granted **nothing**. Formats the raw result into
  the closed output schema `run` prints
  (`{exit_code, ok, stdout, stderr, summary}`). This cross-slot
  isolation is the point: `format` code can never reach `exec`.

## Overlay directories

A directory containing:

- `manifest.json` — an `OverlayManifest` (see
  [docs/overlays.md](../../docs/overlays.md)). Its `input_schema` /
  `output_schema` must **exactly match** the target slot's schemas,
  and every `required_capabilities` entry must exactly match a
  grant for that slot, or admission rejects it.
- One `.js` file per module, found recursively. The module id is
  the path relative to the directory without `.js`
  (`format.js` → `format`, `test/check.js` → `test/check`).
- Optionally, declared-test modules named by the manifest's `tests`
  list (see below).

## Shipped scenarios

### Working: `overlays/format/compact-json`

Replaces `format`, requires no capabilities, and ships a declared
test (`test/check`). Instead of passing streams through verbatim
it collapses whitespace and summarizes as `ok:<stdout>`:

```sh
cargo run -p sandbox-example -- --state-dir /tmp/clay-smoke submit examples/sandbox/overlays/format/compact-json
cargo run -p sandbox-example -- --state-dir /tmp/clay-smoke activate format/compact-json
cargo run -p sandbox-example -- --state-dir /tmp/clay-smoke stack
cargo run -p sandbox-example -- --state-dir /tmp/clay-smoke run "echo hi"
# {"exit_code":0,"ok":true,"stdout":"hi","stderr":"","summary":"ok:hi"}
cargo run -p sandbox-example -- --state-dir /tmp/clay-smoke drop format/compact-json
```

### Rejected: `overlays/format/rejected-exec`

Declares the `format` slot's schemas correctly but demands an
`exec` capability the slot never grants. `submit` exits non-zero
and names the failing check:

```
error: overlay 'format/requires-exec' rejected:
  schema: pass
  capability: FAIL (overlay requires effect 'exec' with constraint {...} which is not granted to slot 'format' (exact-match required))
```

The active stack is unchanged. (A mismatched output schema is the
other canonical rejection — it fails the schema check instead.)

## State dir and re-admission (no trusted restore)

```
<state-dir>/
  stack.json                 active overlay names, in activation order
  overlays/<name>.json       persisted submissions (name mirrored as a path)
  kv.json                    get/put store
  history.jsonl              submit/activate/drop + failed re-admission events
```

**Every** CLI invocation rebuilds the runtime from the fixed base
and re-admits each persisted active overlay through
`submit()` + `activate()` before doing anything else. Nothing is
trusted from disk: a tampered persisted overlay (edited manifest,
broken source, stale schemas) fails re-admission and the command
exits non-zero with the reason, rather than running modified code.
`activate` likewise re-admits the persisted overlay in its own
process — an `AdmittedOverlay` token only ever exists in-memory,
minted by the admission pipeline for that process's base.

Recovery from a tamper refusal: restore the persisted overlay file
(`overlays/<name>.json`), remove its entry from `stack.json`, or
delete the state dir. There is deliberately no "force" flag.

## What activation does not catch

Admission loads a throwaway generation only when the overlay
declares tests. An overlay with no declared tests — including one
whose module imports `"fs"` or has a syntax error — is admitted at
`submit` and fails at **`activate`** with `LoadFailed`, leaving the
previous generation serving and the stack unchanged (transactional
hot-swap). The closed-loop test covers both shapes.

## Limitations (example-grade, by design)

- One CLI process at a time per state dir (no locking).
- `exec` has no timeout or output cap of its own; allowlisted
  commands are short-lived utilities. The isolate's wall-time and
  memory limits bound guest JS, not the host handler.
- `run` with a single quoted argument splits on whitespace, so
  arguments containing spaces need the multi-token form
  (`run echo "hello world"`).
- Re-submitting an active overlay name is refused; `drop` first.

## Tests

`tests/closed_loop.rs` drives the compiled binary through separate
OS processes: base run → submit/activate working overlay → new
behavior persists → rejected overlay (non-zero, stack unchanged) →
ambient-authority and syntax-error attempts (`LoadFailed` at
activate, stack unchanged) → tampered persisted overlay refused on
startup → restore → drop → base behavior.
