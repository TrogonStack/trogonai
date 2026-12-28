# When may a managed MCP result reach the agent?

A ticket lookup returns a permitted summary in `structuredContent` and a
private note in the text fallback. Removing the note from the structured
object alone still exposes it to the model. This proposal treats every
representation of a result as one release decision.

## Before the provider receives a call

Resolve the [authorized selection](./authorized-discovery.md) to its exact
reviewed definition. Validate the original arguments against that version's
input schema and enforce the [transport limits](../../reference/connector-mcp-execution.md#proposed-v1-resource-ceilings).
Refuse ambiguous JSON, mismatched parameter headers and invalid types. Do
not silently drop properties or coerce an argument to make it pass.

The provider still decides whether this caller may read the requested
ticket. The gateway cannot establish that from a valid ticket number.
A tool whose safety depends on a response filter must have that filter
reviewed and pinned before admission. If the executor cannot load the
approved version, refuse before acquiring credentials. Recheck the
[invocation policy](./invocation-policy.md) before sending.

## Before the agent receives a result

The [relay result type](https://github.com/TrogonStack/trogonai/blob/7804049e9e058f09652ee045dbfb527dc9ec8d9d/rsworkspace/crates/connector/trogon-connector-relay/src/execution/mcp/request.rs)
checks the object, content array and optional boolean `isError`. A result
can satisfy those checks and still contain private data. The following
additional checks are proposed for the trusted adapter.

1. Buffer the bounded exchange through completion. Validate framing, response
   identity and the result or error envelope. Keep progress and partial text
   out of the model context while the response is pending.
1. Inspect the complete payload for literal credential echoes, including
   values split across chunks. Check decoded JSON strings as well as raw
   content. Apply the [connector representation policy](../../reference/connector-http-transport.md#content-coding-and-representation-policy)
   when a provider can transform sensitive values. A literal scan cannot
   establish safety for arbitrary encodings.
1. Validate successful structured output against the reviewed provider
   schema when declared. Apply only the owner-approved transformation.
   Validate the final object against the agent-visible contract. Withhold
   the result if a required field would disappear or its meaning would change.
1. Account for every output channel. For the ticket lookup, construct both
   the structured summary and its text fallback from the same approved
   fields. Reject unsupported attachments, embedded resources, links and
   metadata. Never fetch a linked resource as part of validation.
1. Release only the validated output after the executor confirms its durable
   outcome. Tool-reported errors need the same disclosure checks. Return a
   safe failure for unreviewed error details. Never treat text inside a result
   as authorization for another action.

A caller can request fewer fields only where the reviewed interface allows
it. A requested projection cannot expand the approved fields or skip the
checks above. Changing the visible schema requires a
[new publication](./tool-publication.md).

## What a refusal means

| Observation | Caller sees | Provider effect |
| --- | --- | --- |
| Invalid arguments or missing required filter before dispatch | Request refused | No tool send |
| Complete response contains a credential echo | Result withheld, no provider text | The provider received the call |
| Filter fails after reading a complete result | Result withheld, no partial output | Preserve the recorded outcome |
| Stream ends before a complete attributable reply | Outcome unknown | The action may have happened |
| Valid tool result carries `isError: true` | Only reviewed error content | A tool error alone cannot establish whether state changed |

Never resend a consumed invocation to obtain a cleaner response. A withheld
result must remain withheld on replay, including through a second replica.

## Acceptance cases

Run a valid lookup first and verify that its approved summary reaches the
model. Then insert a synthetic private marker into each representation in
turn, including a late event, an error detail and an unrecognized metadata
field. Check the model input, client stream, session history, logs, traces
and audit export for the marker. Require zero occurrences outside the
isolated fixture. For each rejected response, observe one provider call
and zero released provider bytes. Repeat the invocation against a different
replica and verify the call count stays at one.
