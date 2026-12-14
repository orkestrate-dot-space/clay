# What Clay checks and what the host owns

Clay is an engineering preview. Treat installing a Plugin as a decision to run code. Review the source, origin, inputs it can observe and authority of the layers it can call. Limit who can modify persisted code or activation lists.

## From package to live code

* The host chooses a base, Slot contracts, grants, resource ceilings and real Effect handlers. Each Slot exposes a decision the host is willing to delegate.
* `Runtime::submit` checks the manifest against the current stack. The target schemas must match, each grant must fit exactly and budgets must fit the ceiling. Declared tests use a throwaway generation with mock Effects. An exception or literal `false` fails. An empty list passes. A Plugin's own tests cannot establish independent correctness.
* A successful submission yields a token bound to the base digest. Hosts using a [contract suite](compatibility.md) check the composed behavior independently at activation. `activate` composes and loads the candidate before publishing it. A syntax error can still surface here. A dry run should include activation on a separate runtime.
* `Runtime::invoke` validates the Slot input and output against the serving generation's schemas. Callers already in flight finish on their pinned generation. Removing a Plugin restores definitions only.

## Host responsibilities

**Validate actions.** Effect dispatch checks registration, capability, exact grant constraint and the call budget. Effect schemas describe the interface. The handler must validate arguments and results, enforce tenant access and business rules, and limit returned data. Equality of a constraint token does not interpret a policy against the request. Keep mandatory restrictions in the handler even when users can change a policy Slot.

**Review composition.** A wrapper with zero direct grants can still see its input, call the previous layer and observe its result. The previous layer uses its own grants. Cross-Slot imports require the reachable grants to fit the importing layer. Review both authority and data flow. Keep credentials out of guest inputs, results and diagnostics.

**Set limits.** The QuickJS backend restricts module resolution and supplies no ambient file, network, environment or process APIs. Layers share an instance. Successful instances can be reused within a generation. Concurrent calls can allocate separate instances. Set process-level quotas and concurrency limits separately. Limit host work independently, including work that may outlive a guest timeout. Isolate mutually distrustful tenants at a stronger boundary.

**Own distribution and recovery.** Re-admit on restore. Admission checks compatibility and permissions, and cannot detect every source edit or verify publisher identity. Pin reviewed packages and protect the state directory. Keep independent product tests, a last working configuration and an operator recovery path. Use idempotency or compensation for external effects where possible.
