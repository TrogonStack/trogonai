# Which tools should an agent discover?

Suppose a support agent may look up tickets but cannot export customer
records. A search for customer history should return the lookup tool even
if the export tool would have scored higher. Ranking the whole catalog,
taking the best match and then removing forbidden tools would leave the
agent with an empty result.

This proposal applies the [invocation policy](./invocation-policy.md) to
discovery. Start with standard MCP `tools/list` and `tools/call`. A future
search interface like [PayPal's](./products/paypal-mcp-gateway.md) would use
the same eligible set. Returning a schema means the caller qualifies to
select the tool at that moment. A particular ticket can still be out of
scope when the responder evaluates the arguments.

## Build the view before ranking

1. Establish the authenticated tenant, principal, session and admitted
   bindings. Load current standing and policy evidence. Missing or stale
   authority stops the request before any catalog content is released.
1. Validate complete upstream listings within the
   [executor limits](../../reference/connector-mcp-execution.md#proposed-v1-resource-ceilings).
   Count upstream bytes and tools before filtering. This protects the
   executor even if the caller can see only one definition.
1. Match each candidate to the exact server, resource, owner and definition
   pin. Check exposure, server and tool rules and one complete connection
   permit. Exclude mismatches and unreviewed tools. Apply the
   [refresh rules](./catalog-drift.md) when evidence changes during the read.
1. Build the caller's view from reviewed definitions. Apply search, ranking,
   counts, pagination and suggestions only within that view. For equal scores,
   use a stable order over admitted identities. Never send the full upstream
   listing to the model for filtering.

A caller with no eligible tools gets a successful empty list when the
evidence is complete. If policy or discovery is unavailable, report a
temporary failure without identifying excluded tools. An empty list would
mislead the client into caching an outage as an access decision.

## Keep selection stable across pages

For the first route, use one server and its exact upstream names. Before
aggregating servers, assign distinct client-visible names for collisions
and bind each to one admitted target for the session. Adding another
server must never redirect a previously selected name. Reject ambiguous
calls. Keep the original case-sensitive name for upstream dispatch.

Use an opaque cursor for the caller's filtered view. Bind it to the
session, query, ordering, catalog revision, authorization generation and
relevant policy and exposure revisions. Keep upstream cursors private.
Recheck authority before returning each page. If the view changed, require
a fresh listing. Never return an old page while a refresh runs.

For example, an agent can see `lookup` and `summarize`. An upstream page
contains only a hidden `export`. With a client page size of one, the agent
receives `lookup`, then `summarize`, with no empty intermediate page. If
`summarize` is withdrawn after page one, discard the cursor and restart
from the new view. A prior schema or cursor cannot authorize a call.

## Prove the discovery and call paths agree

Use a disposable provider and independent counters for discovery requests,
credential acquisition and provider tool effects. Keep both the visible
catalog and the larger test catalog inside the upstream limits.

| Change to the fixture | Expected observation |
| --- | --- |
| Add a hidden tool with the best search score | With a result limit of one, the same permitted tool wins. No hidden description, schema, count or suggestion reaches the caller. |
| Give a second principal a different allowlist | Its first page reflects only its own policy. Reusing the first principal's cursor or cached search cannot reveal another entry. |
| Request a hidden name directly, then an unknown name | Both yield the same caller-visible rejection, with zero tool effects. Protected audit records retain the actual reason. |
| Give one permit the right scopes and another the right tool, with neither covering both | No listing or search result for that tool. A direct call produces zero effects. |
| Remove a permit after selection and wait until the reader observes the change | The next listing omits the tool. A direct call using the saved selection produces zero effects. |
| Advance the clock beyond the policy freshness bound while provider discovery stays healthy | No stale page or schema is released. A new call fails before provider dispatch. |
| Admit a lookup but request a ticket outside the caller's project | The responder refuses that object. No ticket data reaches the caller. |

Before adopting semantic search, compare it with exact and lexical matching
on identical authorized views. Track correct selections, missed permitted
tools, context tokens, round trips and time to a completed task. Reject any
candidate that exposes forbidden metadata, regardless of its ranking score.
