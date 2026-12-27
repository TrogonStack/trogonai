# When a published MCP tool changes

A session pins version A of `lookup`. The provider now returns a different
description under the same name. Should a model that selected A yesterday
be allowed to call it today?

Under this proposal, block the call if the provider can no longer serve
the reviewed definition at its bound destination. Preserve the session's
original pin for history. Only [owner review](./tool-publication.md) can
publish the new definition, and only a new admission can select it.

## What the gateway can reuse

The harness already distinguishes the
[identity used to fetch a catalog](https://github.com/TrogonStack/trogonai/blob/7804049e9e058f09652ee045dbfb527dc9ec8d9d/rsworkspace/crates/harness/trogonai-harness-mcp/src/server_runtime/catalog_identity.rs)
from the contents of an entry. Its
[refresh path](https://github.com/TrogonStack/trogonai/blob/7804049e9e058f09652ee045dbfb527dc9ec8d9d/rsworkspace/crates/harness/trogonai-harness-mcp/src/server_runtime/catalog_refresh.rs)
can retain a prior snapshot after a failed fetch. A managed route needs
separate evidence for the provider's current interface and the caller's
current authority.

Key a managed observation by authenticated tenant and principal, connection
and authorization generation, canonical resource, executor profile and
admitted definition set including owner namespaces. Capture that identity
before starting a refresh and compare it again before installing the result.
Discard a late result if another refresh superseded it or the identity
changed. A platform-owned definition can be shared while observations
remain private to each caller.

For the first route, require a complete matching observation at admission
and refresh before each dispatch until a bounded freshness policy is
approved. This adds provider traffic and latency. Count discovery against
the [executor limits](../../reference/connector-mcp-execution.md#proposed-v1-resource-ceilings).
If the refresh fails, keep the last known snapshot for diagnosis and
withhold the affected tools from new selections and calls. An outage alone
does not withdraw an owner's publication.

## How to reconcile observations

Treat a change notification as a reason to recheck the catalog. Also check
servers that never send notifications. Build a candidate privately and
validate the full listing before swapping it into use.

| Observation | Action for the current session | Action for the owner |
| --- | --- | --- |
| A still matches after an unrelated addition | Keep A eligible after live authorization. Hide the new tool. | Review the addition separately. |
| B is published alongside A and the bound target still serves A | Continue using A while it remains exposed and authorized. | Select B for new admissions when ready. |
| The same upstream name now resolves only to B | Suppress A and refuse direct calls. Never substitute B. | Review the changed description, schema, annotations or destination. |
| The provider omits A from a complete listing | Block A for that caller. | Check whether the provider changed scope or removed the tool before withdrawing it globally. |
| A page fails, a cursor repeats or the catalog changes mid-fetch | Discard the candidate and block dispatch until a complete refresh succeeds. | Investigate the fetch failure separately from definition changes. |
| The owner withdraws A or live permission expires | Block immediately even if a fresh observation matches. | Keep the old version available for audit. |

A matching digest covers the reviewed interface. The provider could still
change behavior between observation and execution. Where executing an exact
implementation is essential, require an upstream version guarantee before
admitting the tool. Recheck live authority after discovery and before the
[journaled send](../../reference/connector-mcp-execution.md#what-a-tool-call-can-establish).

## Acceptance cases

Use two principals, two projects with identically named tools and a
disposable provider. Record discovery requests separately from tool effects.
Start each case with a successful call and reset the effect counter.

- Delay a refresh for the first principal. Switch authorization generation
  and finish a newer refresh before releasing the delayed response. The old
  response must neither replace the new catalog nor disclose a schema.
- Change only a description or an `x-mcp-header` annotation. Repeat once
  with a change notification and once without. The original pin stays
  unchanged and the stale call produces zero effects.
- Make a page unavailable, then restore the same definition. During the
  outage require zero effects. After a complete refresh and live permission
  check, one new invocation produces one effect without a new publication.
- Withdraw A during an in-flight refresh. A matching response must leave A
  hidden and blocked. Restore the old content as a fresh revision and verify
  that the withdrawn pin remains unusable.
- Remove a tool for one principal only. The other principal's approved
  lookup still works. Neither project can satisfy a failed lookup by reading
  the other project's record.
