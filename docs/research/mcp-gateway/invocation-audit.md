# How to account for a managed MCP invocation

A caller sees no result after asking a provider to close a ticket. The
operator needs to distinguish a refusal before dispatch, an interrupted
call and a completed action whose output the gateway withheld. Repeating
the request to find out could close the ticket twice.

This proposal maps the [runtime release checks](./runtime-guardrails.md)
to the [connection audit contract](https://github.com/TrogonStack/trogonai/blob/7804049e9e058f09652ee045dbfb527dc9ec8d9d/proto/trogonai/connections/audit/v1alpha1/audit_fact.proto).
The contract describes the required facts. The managed route still needs
end-to-end evidence that it emits and reconciles them.

## Follow one invocation

1. Start with the tenant, connection reference and invocation ID. Verify
   the authenticated principal. For an agent grant, follow `GrantedUse` to
   the platform session, attempt, plan digest and grant reference. Keep
   the provider's MCP session header out of the record.
1. For an admitted call, use `mcp_binding_id` and `mcp_tool` to find the
   exact reviewed definition in the immutable grant. Read the observed
   `permit_ref` and authorization generation. If historical evidence lacks
   the binding, report the gap. A current catalog entry cannot establish
   what a prior session used.
1. Find the denial or the acceptance and completion for the invocation.
   Compare the journal phase with those facts. The
   [executor checks the acceptance acknowledgement](https://github.com/TrogonStack/trogonai/blob/7804049e9e058f09652ee045dbfb527dc9ec8d9d/rsworkspace/crates/connector/trogon-connector-relay/src/execution/journaled_mcp.rs#L750-L785)
   against the invocation and independent audit correlation ID. Verify the
   custody join at that boundary. The fact payload alone has no explicit
   correlation ID field. Require evidence of the mapping before claiming
   a successful join.
1. Check the output decision independently. A completed tool exchange
   can return a tool error or fail the release checks. Record whether
   content was withheld or allowed through the gateway. Client receipt
   requires separate evidence.

## Interpret the evidence

| Observation | What the evidence supports | Recovery |
| --- | --- | --- |
| Rejected at the HTTP edge before a connection was resolved | Only the edge knows the decision | Record a safe reason at the edge. Never invent a connection or grant. |
| Connection use denied before acceptance | No acquisition and no dispatch | Keep the denial as the only use fact for this refusal. |
| Acceptance acknowledgement missing or mismatched | No authority to acquire or send | Stop. Reconcile any persisted acceptance by invocation ID. |
| Accepted, then live revalidation failed before send | The credential may have been acquired. The journal can establish no send. | Record the terminal failure against the acceptance. A pre-acceptance denial would misstate the sequence. |
| Send intent recorded, final response missing | The provider effect is uncertain | Return safe status only. Never dispatch again to resolve uncertainty. |
| Complete provider response rejected by the filter | The provider answered. Its response cannot be released. | Preserve the typed rejection and any independently established effect. Withhold provider content on replay. |

The audit contract calls for reconciliation of overdue acceptances without
a completion as `PROVIDER_OUTCOME_UNKNOWN`. Retry completion writes from a
bounded buffer. Refuse new calls with `AUDIT_UNAVAILABLE` if it fills.
An asynchronous export outage alone must not block an accepted call.
Retrying an audit write never authorizes another provider request.

## Evidence the adapter still owes

The [MCP terminal journal entry](https://github.com/TrogonStack/trogonai/blob/7804049e9e058f09652ee045dbfb527dc9ec8d9d/rsworkspace/crates/connector/trogon-connector-relay/src/execution/journaled_mcp.rs#L1110-L1145)
sets `response_bytes` to zero on completion. The audit completion field
counts bytes read from the provider, capped at the response limit. Measure
it at the transport. Keep released bytes separate. A zero in the journal
cannot establish either an empty upstream response or successful filtering.

With a disposable provider, return a known nonempty response and run it
through an allowing filter and a rejecting filter in separate invocations.
Both must record the same provider byte count. Only the allowed result may
reach the caller. Drop a completion acknowledgement and repeat the status
lookup from another replica. Assert one provider effect per invocation,
one logical outcome per invocation and no replayed provider content.

Keep bodies, input digests, URLs, header values, signatures and raw provider
errors out of audit and traces. Use only validated identifiers and typed
reasons. Apply the [connector retention policy](../../reference/connector-security-profile.md#operator-authority-and-retention)
to replicas, backups and exports. The default for connection audit facts
is 30 days. Trace sampling must never decide whether a required fact exists.
