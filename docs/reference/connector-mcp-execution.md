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

## Proposed upstream transport behavior

These rules apply between the trusted executor and the provider. An inbound
gateway session can survive several provider exchanges. Its identifier,
caller credential and supervisor proof stay local. The executor selects the
outbound protocol from the grant before opening the connection. A version
mismatch stops the exchange without trying another profile.

Both profiles send POST requests with `Accept` advertising `application/json`
and `text/event-stream`. Accept a bounded JSON reply or a server-sent event
stream tied to that request. The local tools-only scope excludes standalone
GET streams, event resumption, subscriptions and new work requested by the
server. Account for progress messages within the same response budget.

### Streamable HTTP 2025-11-25

Follow the [initialization sequence](https://modelcontextprotocol.io/specification/2025-11-25/basic/lifecycle).
Send `initialize` with the bound version, require the same version and tool
capability in the result, then send `notifications/initialized`. The managed
profile declines alternate versions even when a general client could
negotiate one. Send `MCP-Protocol-Version` on subsequent requests.

Under the [2025 HTTP transport](https://modelcontextprotocol.io/specification/2025-11-25/basic/transports),
the provider may assign an `Mcp-Session-Id` at initialization. If assigned,
keep it in trusted memory and attach it to subsequent requests for that
session. Bind it to the tenant, principal, connection, authorization generation,
grant, binding and profile. A change to any of these invalidates reuse.

A 404 on a request with that header requires fresh initialization without
the old ID before further use. Keep the previous invocation consumed. For
a pending tool request, send a bounded `notifications/cancelled` with the
original request ID when cancelling. A disconnected stream alone does not
signal cancellation in this revision.

### HTTP 2026-07-28

The [versioning rules](https://modelcontextprotocol.io/specification/2026-07-28/basic/versioning)
allow an inline first request. This profile requires
[`server/discover`](https://modelcontextprotocol.io/specification/2026-07-28/server/discover)
before exposing tools. Require `2026-07-28` in `supportedVersions` and the
tools capability. Refuse legacy initialization, session headers and fallback.
Discovery supplies compatibility evidence only.

Every request carries `io.modelcontextprotocol/protocolVersion`,
`io.modelcontextprotocol/clientInfo` and `io.modelcontextprotocol/clientCapabilities`
under `params._meta`. The executor supplies its own identity and only the
capabilities it implements. Derive `MCP-Protocol-Version` and `Mcp-Method`
from the verified body. For `tools/call`, derive `Mcp-Name` from `params.name`.
Reject duplicate or conflicting routing fields before acquiring credentials.

Under the [2026 HTTP transport](https://modelcontextprotocol.io/specification/2026-07-28/basic/transports/streamable-http),
closing the request's SSE response signals cancellation. Do not send a
`notifications/cancelled` POST. In either profile, cancellation can race
with a completed effect. Recover the journal outcome without resending.

### Projecting tool arguments into modern HTTP headers

The [tool definition rules](https://modelcontextprotocol.io/specification/2026-07-28/server/tools)
let a server mark an input property with `x-mcp-header`. The adapter must
support the reviewed mapping before admitting that tool. Exclude invalid or
unsupported tools from discovery and direct calls. A changed mapping needs
a new review and admission.

- Follow only nested `properties` from the schema root. Reject annotations
  behind array items, composition, conditionals or references. Require a
  nonempty HTTP token for each suffix and uniqueness ignoring case.
- Read the exact argument path. Omit an absent optional property. Preserve
  false, zero and empty strings. Require a string, boolean or integer in
  the range −9,007,199,254,740,991 through 9,007,199,254,740,991.
- Build `Mcp-Param-{suffix}` using decimal integers and lowercase booleans.
  Encode unsafe text, surrounding whitespace and literal sentinel-shaped
  strings as `=?base64?{standard Base64 of UTF-8 bytes}?=`. Apply the same
  encoding to `Mcp-Name`. Compare decoded values with the verified body.
- Count the encoded fields against the complete header budget. Refuse
  overflow without truncation. Keep projected values out of telemetry and
  audit. A header mismatch can trigger a catalog review, never an automatic
  retry or a silent replacement of the pinned schema.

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
