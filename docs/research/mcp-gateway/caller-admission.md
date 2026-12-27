# Caller admission for the first managed MCP route

This proposal applies [draft ADR 0087](../../adr/0087-mcp-acp-caller-identity-from-subject-and-edge-credential.md)
to the [first release gate](./gaps.md#first-release-gate). The
[current bridge](../../reference/agent-protocols.md#mcp) shares one NATS
connection. A generated peer ID can route a response, but it cannot establish
who may receive it. Keep managed destinations unreachable from that shared
connection while migrating callers.

## What happens on each HTTP request

Consider a client that opens a session, lists tools and later calls one. The
session can outlive both the access token and the broker connection. The
following checks therefore apply on every request, including a stream resume
or session deletion.

| Condition | Proposed result | Evidence |
| --- | --- | --- |
| Public protected-resource metadata request | Return the canonical MCP resource and configured issuer | No MCP session or broker publication |
| Missing or invalid bearer, including a token for another audience | Return 401 with a Bearer challenge pointing to resource metadata | No MCP publication |
| Signed request with invalid proof or a presenter different from the verified bearer subject | Refuse even when the deployment permits bearer-only clients | No fallback to bearer-only admission |
| Valid identity with insufficient endpoint scope | Return 403 | No MCP publication |
| Valid caller presenting another principal's session ID | Refuse before accessing the session's transport | No delivery or change to the owner's session |
| Admitted caller on a new session | Bind the verified principal to the session and its broker connection | Record the admission mode and principal without recording credentials |

The edge sends the sealed bearer to the callout for verification. Only the
callout can establish the principal and issue a broker grant. The edge checks
a supplied proof and its binding to the caller. The grant must expire no
later than the credential. Host and Origin checks remain independent of
these decisions. An admitted caller still needs permission for each tool.
[Managed MCP tool execution](../../reference/connector-mcp-execution.md)
describes how the relay checks a grant before a provider call.

## When the broker grant expires

Suppose a list request succeeds on connection A. Before the next call, A
enters the renewal margin. Use the credential on the new request to obtain
connection B. Require the same principal and install its subscriptions before
allowing new work. Serialize renewal per session so concurrent calls cannot
both replace A or dispatch one invocation twice.

If renewal fails, end the session and return 401 without publishing on A.
If no new request arrives, close an idle event stream at expiry. Never retain
the previous bearer to renew it. A dropped stream leaves the outcome of any
in-flight action to the invocation record. Reconnecting cannot authorize a
second send.

## What the broker and responder must enforce

The draft places the principal in fixed positions relative to the configured
prefix. For the default prefix the draft would use these subjects.

```text
mcp.v1.server.{server_id}.{kind}.{id}.tools.call
mcp.v1.client.{client_id}.{kind}.{id}.sampling.create_message
```

The broker confines a caller to its own principal positions. The responder
parses those positions, checks business permissions and carries the same
principal into client-directed traffic. The managed responder must reject
legacy subjects without a principal. Headers and the JSON body cannot supply
a missing identity. Keep canonical bodies as specified in
[ADR 0041](../../adr/0041-canonical-mcp-jsonrpc-bodies-over-nats.md).

## Evidence required before routing real traffic

Use a disposable broker and two principals. Observe publications separately
from provider effects. A denied tool can reach a policy decision after an
authenticated bus request, while a rejected credential must stop earlier.

- Show that each principal receives its own client-directed requests and
  neither can publish or subscribe as the other. Repeat through a direct
  NATS client to isolate the broker check from the HTTP check.
- Advance a controlled clock through renewal and expiry. Verify that concurrent
  requests keep their original invocation identities and that no work is sent
  on an expired connection. Test callout unavailability separately.
- Withdraw access after listing while the session and broker grant remain
  valid. Require a denied call, zero provider sends and a fresh list without
  the tool. This isolates live policy from credential expiry.

Keep the managed route disabled if any check fails. Reverting a deployment
must leave the managed destination isolated from the legacy bridge.
