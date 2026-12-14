# Plugin compatibility and migration

## Phase 1 in this checkout

Clay supports independent Slot contract versions, package digests and host-owned contract tests. Hosts can opt in incrementally. These APIs ship in v0.1.0.

### Version a Slot

Use `Slot::with_contract_version(Version::new(1, 0, 0))` after construction. A Plugin declaring a sub-slot can set `contract_version` in its declaration. Versions belong to individual interfaces. Changing a contract changes the base digest when it belongs to the base. The host release and Plugin package versions remain independent.

A Plugin may add this field to its manifest.

```json
{
  "compatibility": {
    "product": "codemode",
    "slots": { "discover": "^1.0.0" }
  }
}
```

The product ID must equal the name passed to `Base::new_named`. The Slot map must include the target. Include other existing Slots the Plugin depends on, including those introduced by earlier Plugins. Requirements use Rust semver syntax. Use `=1.0.0` for an exact pin and `>=1.1.0, <2.0.0` for an interval. Prefer exact pins before 1.0.

Admission checks requirements during the schema step. Composition checks them again against the actual ordered candidate, including after removal. A missing contract, wrong product or incompatible version blocks an explicit requirement. Exact schema equality, grants and budgets still apply. Older manifests without compatibility metadata retain normal admission and appear with `compatibility: null` in inspection. Their version compatibility is unknown. Older Clay releases may ignore these fields.

### Identify a package

`Overlay::package_digest()` returns `sha256:` followed by 64 lowercase hex digits. Version 1 hashes the bytes of `clay-package-v1` followed by a zero byte and the compact JSON serialization of the parsed manifest and modules. Object keys are sorted recursively and modules sorted by ID. Manifest array order and source text, including helper and test code, matter. JSON whitespace, file enumeration order, original TypeScript and other files outside the runtime package do not. This identifies runnable content and cannot authenticate its publisher.

`Runtime::inspect()` reports `slots[id].contract_version`, `active_overlays[i].package_digest` and `active_overlays[i].compatibility`. Hosts choose how to persist and compare these values. Codemode pins names, versions and digests together in activation order.

### Enforce behavior independently of the Plugin

Rust hosts can use `Runtime::new_with_contracts` and a `ContractSuite`. Each `ContractTest` has an input and expects either output satisfying a predicate or an invocation refusal. A refusal checks the error category only. It does not establish why the invocation failed. Supply deterministic synthetic responses through the suite's fixture function. Never call a real service in that function.

The base and every proposed activation or removal run against a throwaway generation with fixture handlers before Clay loads the serving generation. A failed check preserves the previous generation. Passing `submit` alone only establishes admission. A host must exercise activation to verify these tests. `Runtime::new` remains available for hosts without a suite. See [executable tests](../crates/clay-isolate-quickjs/tests/contracts.rs).

## Phase 2 in this checkout

Export a named host with `clay_core::compatibility::ContractSnapshot::from_base(&base, &effects)?`. Serialize it with serde_json. On the current host, deserialize the candidate export as a `ContractSnapshot` and call `current.compare(&candidate, &installed_in_activation_order)?`. The result is a serializable `CompatibilityReport`.

Format 1 compares product versions, Slot contract versions, schemas, grants, budget ceilings and Effect specs. Each entry in `changes` uses a JSON Pointer path and an operation. An add carries `after`, a remove carries `before` and a replace carries both. Objects compare recursively, arrays as a unit. This is a diff for inspection. It cannot be applied as JSON Patch.

The top-level status is the worst result among the installed Plugins. With an empty stack, it is compatible even if the host has changed. Always inspect the changes when checking the host itself.

- `blocked` identifies a known conflict such as a mismatched contract range, an exact schema mismatch, a lost required grant, an excessive requested budget or an earlier blocked layer.
- `review` flags uncertain compatibility including a legacy manifest, a changed required Effect, an inherited budget change or a new grant on the target Slot.
- `compatible` means no conflict was found in these static checks.

The ordered report includes package digests and reason codes. It follows declared requirements, earlier layers and declared sub-slots. Use a previously admitted stack. A contract file carries no executable code or behavioral fixtures. Static comparison cannot verify behavior, discover undeclared dependencies or authorize an upgrade. Re-admit and activate against the actual candidate with the host suite before switching.

## Later phases under discussion

There is no automatic package selection, upgrade planner, migration command or complete host rollback yet.

## Promise to users

A team can keep its search customization while upgrading an unrelated part of its product. Before upgrading, it can see which changes will continue working, which need edits and which would gain authority. A failed upgrade leaves its working installation available.

## Give each public Slot its own contract

The host publishes a stable product ID and a contract per Slot. Each contract includes a Slot ID, semantic version, input and output schemas, Effect interfaces, limits and behavioral examples. Plugin package versions, host releases and the Clay runtime version evolve independently.

A future installer could plan changes across multiple packages using these requirements and explicit dependencies. It should preserve activation order and reject ambiguous combinations.

| Host change | Version rule | Upgrade action |
| --- | --- | --- |
| Internal optimization preserving documented behavior | Patch | Re-admit and run host tests |
| New optional feature leaving existing wire contracts identical | Minor | Keep old grants and recheck dependencies |
| Schema edit, even a new optional field | New contract revision | Require an exact match, an explicit adapter or a rebuilt Plugin |
| Removed behavior, changed semantics or incompatible Effect interface | Major | Offer a parallel versioned Slot or migration, otherwise block |
| Additional authority or larger Plugin budget | Separate review | Explain the delta and require approval independently of version |

Never infer permission from an expanded host ceiling. Resolve declared sub-slots and cross-Slot dependencies too. Preserve explicit wrapper order, reject cycles and competing replacements, and identify which package must move or change. The host owns compatibility fixtures for behavior a schema cannot express.

## Upgrade the entire stack together

1. **Record** the last working host build, base digest, ordered package digests, contract versions, explicit grants and budgets. Keep immutable package bytes available. Lockfiles need protected storage.
2. **Plan** the target against that record without changing live state. Report a reason for each blocked Plugin and each dependent. Never silently disable a policy.
3. **Prepare** a candidate in a separate runtime. Apply reviewed transformations to copies. Validate exact schemas again. Run normal admission, activation and host-owned integration fixtures using controlled test handlers. Treat a generated migration as a reviewable diff.
4. **Commit** by publishing one complete revision and atomically switching the active pointer. Fence concurrent writers with the original revision. Keep the prior runtime for in-flight calls and retain the prior revision for rollback.
5. **Recover** by restoring the previous host and locked stack through admission. Migrate durable data separately with backups and a defined recovery plan. Reverting code cannot reverse external operations.
