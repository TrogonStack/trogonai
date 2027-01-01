# Delivery roadmap for the managed MCP gateway

Start with a project-owned connection, one agent, a second caller with no
access and one reviewed read-only ticket lookup. A successful lookup shows
that the route works. Removing permission after discovery and observing
zero additional tool calls shows that the route honors revocation once the
policy change reaches it.

This roadmap sequences the [gap assessment](./gaps.md). The stages below
are proposed work. Publication of the research does not approve a draft
ADR, enable a profile or establish that a deployed gateway passed a test.

## Decisions that block the first route

| Decision | Proposed starting point | What depends on it |
| --- | --- | --- |
| Where is caller identity established? | Resolve [draft ADR 0087](../../adr/0087-mcp-acp-caller-identity-from-subject-and-edge-credential.md) for MCP. Bind each HTTP session to the principal verified by the callout. | Broker permissions, reply routing and renewal |
| Who can change a definition? | Agree on the publisher, reviewer authority and canonical digest input in [tool publication](./tool-publication.md). Keep approval separate from exposure. | Reproducible pins and drift detection |
| When does server access authorize a tool? | Decide whether reviewed reads inherit server access. Use an explicit tool permission in the pilot so inheritance cannot affect the result. | [Invocation policy](./invocation-policy.md) and listing parity |
| Which executor is eligible? | Pick the exact [profile](../../reference/connector-mcp-execution.md) supported by the pilot provider and every trusted participant. Block unknown or mixed support. | Credential scope, request limits and cancellation |
| How does a caller recover a lost reply? | Define who may read status for the original invocation and where the supervisor retains its reference. | [Session recovery](./session-recovery.md) and replica rollout |

## Build in dependency order

### Establish the caller boundary

Start with the HTTP listener, NATS callout and responder in a disposable
environment. Exercise [admission](./caller-admission.md) before connecting
a provider. Prove an invalid credential produces no MCP publication and a
second principal cannot resume the first session or receive its callbacks.
Renew a short-lived broker grant and show that failed renewal stops new
traffic. Keep managed destinations inaccessible to the legacy bridge.

### Prepare the catalog and executor independently

- **Catalog.** Publish the lookup under one immutable owner. Add a second
  project with an identically named tool. Verify [authorized discovery](./authorized-discovery.md)
  and [catalog drift](./catalog-drift.md) against both. A stale selection
  must never resolve through the other project.
- **Executor.** Run the [connector acceptance cases](../../reference/connector-conformance.md#managed-mcp-executor-acceptance)
  against the selected adapter, broker and journal. Verify the bound
  destination and credential role. Prove that a rejected response releases
  no provider content and that a consumed invocation cannot cause a second
  effect.

These paths can proceed in parallel after their respective decisions.
Join them only when both use the same owner, definition pin, connection,
resource and profile. An approved catalog entry alone cannot authorize
an executor to acquire credentials.

### Prove the complete route

Drive the following sequence through the client endpoint. Count provider
`tools/call` requests independently from discovery and control traffic.
Preserve the observed policy revision with each decision. Run the sequence
from a clean fixture for each [marker placement](./runtime-guardrails.md#acceptance-cases)
so the cumulative counts apply to each run.

| Action | Expected evidence | Cumulative tool calls |
| --- | --- | ---: |
| List and invoke the approved lookup | One approved schema, one safe result and a correlated [audit record](./invocation-audit.md) | 1 |
| List and call by name as the second principal | No matching metadata and a refusal | 1 |
| Select again as the first caller, withdraw every applicable agent and ancestor permit and wait for the reader to observe the revocation | Record the propagation delay separately | 1 |
| Invoke the saved selection and list again | Refusal before dispatch and no matching schema | 1 |
| Restore authorization through fresh admission and return a valid result with a synthetic private marker in the selected representation | Recorded response, zero provider bytes released and zero marker occurrences outside the isolated fixture | 2 |
| Reconnect and recover that invocation | Authorized status only, without another send | 2 |

Run the [failover cases](./failover-cases.md) with independent processes
before enabling shared routing. Preserve the build, profile, policy revisions,
journal transitions and observed counts. A missing observation leaves that
gate unproven.

## Rollout and rollback

Limit the first deployment to the reviewed project, server and lookup.
Stop new admissions on metadata leakage, an unexplained provider send,
unavailable authority or an untrusted journal. Withdraw exposure and fence
affected workers. Preserve receipts and reconcile outstanding outcomes
before reopening. Never route around a failed check through a generic proxy.

Expand one dimension at a time. Add a second server to exercise name
collisions, then compare search with filtered listing on identical tasks.
Keep writes, personal delegation and additional transport profiles behind
their own permission, recovery and provider evidence.
