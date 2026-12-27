# Managed MCP tool execution

The [caller admission proposal](../research/mcp-gateway/caller-admission.md)
covers who may enter the HTTP gateway. A managed tool call crosses a second
boundary. The trusted supervisor must identify the exact connection grant,
tool and destination that the relay may use. The gateway credential stays at
the inbound edge. The [connector authorization profile](./connector-mcp-authorization.md)
governs OAuth for the upstream resource.

This reference distinguishes wire requirements from checks implemented in
the broker and relay. Neither a valid protobuf fixture nor a passing relay
unit test establishes that a deployed endpoint supports a profile.

## Executor selection

The [executor profile enum](https://github.com/TrogonStack/trogonai/blob/7804049e9e058f09652ee045dbfb527dc9ec8d9d/proto/trogonai/connections/types/v1alpha1/mcp_executor_profile.proto)
defines closed, tools-only profiles.

| Value | Profile | Transport revision |
| --- | --- | --- |
| 1 | `MCP_EXECUTOR_PROFILE_TOOLS_STREAMABLE_HTTP20251125_V1` | Streamable HTTP, 2025-11-25 |
| 2 | `MCP_EXECUTOR_PROFILE_TOOLS_HTTP20260728_V1` | HTTP, 2026-07-28 |

Require the exact profile across the trusted participants. An unknown,
unspecified or unsupported value disables execution. The OAuth revision
alone cannot select a transport. Changing a profile's limits requires a new
enum value.

The [execution binding](https://github.com/TrogonStack/trogonai/blob/7804049e9e058f09652ee045dbfb527dc9ec8d9d/proto/trogonai/connections/types/v1alpha1/mcp_execution_binding.proto)
pins the relay origin, upstream resource, credential role, profile and
reviewed definitions for the life of the grant. Renewal preserves them.
The relay origin identifies the trusted executor. The upstream resource
identifies the OAuth audience. A caller cannot substitute one for the other.

| Field | Enforced shape or contract limit |
| --- | --- |
| Definitions per binding | 1 to 128, with unique upstream names and unique canonical tool IDs |
| Upstream tool name | 1 to 128 characters, case sensitive. The relay rejects control characters. |
| Canonical tool ID and version | At most 256 and 128 characters respectively |
| Credential role | 1 to 128 characters |
| Relay origin | HTTPS origin, 9 to 2,048 characters, no path, user information, query or fragment |
| Decoded request context | At most 4 KiB |
| Signed request lifetime | At most 60 seconds and bounded by grant expiry |

The decoded context limit applies only to the control message. The request
body and HTTP header section have separate budgets.

## Proposed V1 resource ceilings

These proposed platform limits apply to both tools-only profiles. They need
[adapter conformance evidence](./connector-conformance.md#managed-mcp-executor-acceptance)
before activation. The protobuf types establish
the profile identities and binding constraints above. They cannot demonstrate
that a reader stops at a byte limit or that a deadline survives pagination.
Keep execution disabled for participants that cannot enforce the selected
profile. Local policy may lower a limit. Raising a registered ceiling requires
a new profile value.

| Resource | Proposed maximum | Accounting boundary |
| --- | ---: | --- |
| Request JSON | 256 KiB | Exact UTF-8 body before credential acquisition or dispatch |
| Response | 2 MiB | Each JSON message or server-sent event and the entire response combined |
| Server-sent events | 1,024 frames | Per request, including comment and control frames |
| Header section | 16 KiB and 128 fields | Each direction independently, including protocol, proof and credential fields |
| Discovery | 16 pages and 128 tools | Across one complete listing, before exposing results |
| Tool definition | 64 KiB | Includes the schema and annotations |
| All definitions | 2 MiB | Accumulated across discovery pages |
| JSON nesting | 32 levels | For requests, responses and schemas |
| Schema complexity | 2,048 nodes per tool | Across the tool's schemas, within the definition byte limit |
| Connection establishment | 5 seconds | Within the request deadline |
| Inactivity | 10 seconds | Within the request deadline |
| Request | 30 seconds | Ends earlier if the grant expires |
| Complete discovery | 30 seconds | Shared by every page and capped by grant expiry |
| Concurrent requests | 4 per grant | Includes calls, discovery and control traffic |

Use binary units. Count content bytes after removing HTTP transfer framing.
Accept identity content encoding only. Apply the [HTTP header accounting
rules](./connector-http-transport.md#bounds-and-accounting) to the full
section, including the encoded context. Count raw event stream bytes,
including delimiters, even when the parser discards a comment. Never reset
the byte budget at a chunk or event boundary. Buffer bounded results until
validation and credential filtering finish. A failure after dispatch can
withhold output but cannot undo a provider effect.

Stop discovery if a cursor repeats, a tool name or canonical ID appears
twice, or the catalog changes during traversal. A continuation on the last
allowed page means the listing is incomplete. Discard the candidate listing
without publishing a partial catalog. Check the aggregate before filtering
out unapproved definitions so hidden tools cannot consume unlimited memory.
Never fetch remote schema references to complete validation.

For example, a server can return 40 definitions of 60 KiB each. Every
definition fits individually and the tool count fits, but the aggregate
exceeds 2 MiB during the 35th definition. Refuse the listing even if the
caller would see only one of those tools.

## Supervisor to relay

The [request context contract](https://github.com/TrogonStack/trogonai/blob/7804049e9e058f09652ee045dbfb527dc9ec8d9d/proto/trogonai/connections/access/v1alpha1/mcp.proto)
requires a POST to `{relay_origin}/v1/connection-mcp` with no query or
suffix. The body is the exact MCP JSON. The `Trogon-Connection-Context`
header carries the unpadded base64url encoding of `McpRequestContext`,
which pairs a grant and binding reference with an invocation ID.

Reject unknown or duplicate context fields. Verify the original bytes before
reserializing anything. The `connection` signature uses the attested Ed25519
key and covers the method, target URI, content digest, context, content type,
Accept, Accept-Encoding and every admitted end-to-end header. The nonce equals
the invocation ID. Require creation and expiry times. Derive the method and
tool from the verified body and reject conflicting headers. Strip control
headers and proofs before provider egress.

Only `tools/list` and `tools/call` are caller submissions. The executor owns
protocol initialization and control traffic and accounts separately for each
send. Filter listings by current exposure, pinned definitions and applicable
live permission. Repeat these checks for direct calls even if a caller
skipped discovery. An exact name match alone cannot authorize a changed
definition.

## What a tool call can establish

The [broker admission check](https://github.com/TrogonStack/trogonai/blob/7804049e9e058f09652ee045dbfb527dc9ec8d9d/rsworkspace/crates/credential/trogon-secrets-service/src/broker/admission.rs#L718-L775)
matches the MCP binding, OAuth resource, role and release profile. It checks
the destination against connection origins and approved egress hosts. The
[journaled executor](https://github.com/TrogonStack/trogonai/blob/7804049e9e058f09652ee045dbfb527dc9ec8d9d/rsworkspace/crates/connector/trogon-connector-relay/src/execution/journaled_mcp.rs#L708-L913)
claims the invocation, requires durable audit acceptance, acquires the
credential through the broker, revalidates authority and requires acknowledged
send intent before handing the call to the adapter.

| Observation | Safe interpretation |
| --- | --- |
| Audit acceptance, acquisition or live revalidation fails before send intent | No provider call is authorized. |
| Send intent acknowledgement is lost | The executor cannot send on that basis. Recovery may report an unknown outcome. |
| The provider effect is uncertain | Preserve uncertainty. The adapter must never retry or follow a redirect. |
| A consumed invocation arrives again | Return safe status without another effect or replaying provider content. |

The [relay result checks](https://github.com/TrogonStack/trogonai/blob/7804049e9e058f09652ee045dbfb527dc9ec8d9d/rsworkspace/crates/connector/trogon-connector-relay/src/execution/mcp/request.rs)
require an object containing a `content` array and an optional boolean
`isError`. A tool can report an error after the provider received the call.
A rejected response likewise cannot establish that a send never happened.

## Evidence still required

The [relay tests](https://github.com/TrogonStack/trogonai/blob/7804049e9e058f09652ee045dbfb527dc9ec8d9d/rsworkspace/crates/connector/trogon-connector-relay/src/execution/journaled_mcp/tests.rs)
exercise the executor with controlled dependencies. For the
[managed route release gate](../research/mcp-gateway/gaps.md#first-release-gate),
observe the client response, journal and backend independently. Revoke a
permit after listing, repeat a consumed invocation against another replica
and interrupt a response after the backend records the effect. The expected
additional provider sends are zero for revocation and replay. The interrupted
call may have reached the provider once. Recovery must leave that count unchanged.
