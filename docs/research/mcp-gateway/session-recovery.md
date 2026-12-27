# Recovering a managed MCP call after a replica fails

A client asks to close a ticket. The gateway disappears before the client
receives a reply. The provider might have closed the ticket, and a relay on
another machine might still be waiting for the response.

For the first managed route, reconnect with a new transport session and
recover the original invocation's status separately. Keep live session
migration out of the release gate. This proposal applies the
[connector relay recovery contract](../../reference/connector-relay-recovery.md)
to the [MCP gateway](./gaps.md#expansion-after-the-first-route).

## What survives the disconnect?

| State | Owner | Recovery rule |
| --- | --- | --- |
| Inbound HTTP session, generated peer ID and pending JSON-RPC replies | Serving bridge process | Start a fresh session when the owner is lost. Never route a late reply to a new peer that happens to reuse a request ID. |
| Caller identity and tool visibility | Admission and policy services | Authenticate again, check current authority and rebuild the filtered catalog. A prior listing cannot restore withdrawn access. |
| Upstream MCP transport | Trusted provider adapter | Follow the [selected transport profile](../../reference/connector-mcp-execution.md#proposed-upstream-transport-behavior). Discard a lost legacy session ID. Modern HTTP has no provider session to resume. |
| Managed invocation and completion evidence | Supervisor and relay journal | Preserve the original grant and invocation references for reconciliation. Never infer the outcome from a client timeout. |

The bridge uses a [local session manager](https://github.com/TrogonStack/trogonai/blob/7804049e9e058f09652ee045dbfb527dc9ec8d9d/rsworkspace/crates/mcp/mcp-nats-server/src/runtime.rs#L74-L101)
and a [process-local pending map](https://github.com/TrogonStack/trogonai/blob/7804049e9e058f09652ee045dbfb527dc9ec8d9d/rsworkspace/crates/mcp/mcp-nats-server/src/runtime.rs#L568-L609).
Route follow-up traffic to the owning replica while it is healthy. During
a planned drain, stop assigning new sessions there and let active requests
finish within their deadlines. If the owner vanishes, expire its session.
A shared NATS subscription alone cannot reconstruct its pending requests.

## Reconnect without sending again

Before dispatch, the trusted supervisor needs a durable association between
the original operation and its relay receipt. Scope it to the authenticated
tenant, full grant parent, grant ID and invocation ID. Keep the association
outside the disposable HTTP session. A JSON-RPC ID is meaningful only within
its request context and can be reused after reconnect.

After [caller admission](./caller-admission.md), authorize status access
against the original operation independently of permission to start a new
call. Check the tenant, principal and original session ownership. A caller
who supplies a receipt identifier alone learns nothing. A replacement
grant cannot take ownership of the old receipt.

The gateway still needs a defined, authorized status lookup. This proposal
does not add an MCP method. Until a lookup exists, report an unresolved
outcome and use the [operator evidence](./invocation-audit.md). Never send
another `tools/call` as a status probe.

| Authoritative evidence | Action on reconnect |
| --- | --- |
| The relay owner is still active | Allow it to finish. Do not take over a send because the HTTP edge failed. |
| Owner lost in `CLAIMED` or `AUDITED` | Fence the old owner and use a revision-checked transition to `NOT_SENT` only if no send intent committed. Keep the invocation ID spent. |
| `SEND_INTENT` with a lost owner | Reconcile durable completion. If none can be established after fencing, record `OUTCOME_UNKNOWN`. A replacement never performs the send. |
| Terminal receipt | Return only authorized status. A completed exchange does not establish business success or client receipt. Never replay provider content. |
| Missing, inaccessible or untrusted evidence | Refuse automatic retry. Recover authoritative state before making a claim about delivery. |

The [journaled executor](https://github.com/TrogonStack/trogonai/blob/7804049e9e058f09652ee045dbfb527dc9ec8d9d/rsworkspace/crates/connector/trogon-connector-relay/src/execution/journaled_mcp.rs#L705-L745)
checks expiry and claims an invocation before work. Its internal replay
statuses do not establish that clients have a recovery API. The journal
can prevent a second send for a consumed identity. It cannot recognize
the same business action submitted under a fresh identity.

## When can the caller try again?

For the ticket example, inspect current ticket state through a separately
authorized read if the outcome is unknown. A closed ticket may satisfy the
user's goal without proving which actor closed it. An open ticket alone
cannot rule out a delayed write. Require explicit reconciliation or a
provider-specific idempotency policy before attempting a replacement action.
Keep grant renewal, receipt retention and snapshot restoration subject to
the [relay restoration rules](../../reference/connector-relay-recovery.md#renewal-pruning-and-restoration).
