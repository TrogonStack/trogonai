---
number: "0016"
slug: protobuf-rpc-over-nats-micro-binding
status: accepted
date: 2026-07-04
---

# ADR#0016: Protocol Buffers RPC over NATS micro Binding

## Context

[ADR#0009](./0009-protocol-buffers-wire-contracts.md) makes Protocol Buffers the
wire contract for first-party owned service and message contracts.
[ADR#0011](./0011-jsonrpc-over-nats-binding.md) defines how the [JSON-RPC](../glossary/json-rpc) family
([ACP](../glossary/acp), [MCP](../glossary/mcp), [A2A](../glossary/a2a)) is carried over the [NATS](../glossary/nats) backbone, but it is explicitly scoped to
JSON-RPC. There is no equivalent rule for how a first-party **protobuf** service
is carried over NATS, so any such service would have to invent its own subject
scheme, success/error signaling, and discovery.
[ADR#0011](./0011-jsonrpc-over-nats-binding.md) exists because three JSON-RPC
mappings diverged and lost errors; a protobuf service on NATS is exposed to the
same class of drift with no governing rule.

`trogon-proto` already ships
[`trogon.nats.micro.v1alpha1`](https://github.com/TrogonStack/trogon-proto/blob/main/proto/trogon/nats/micro/v1alpha1/options.proto),
a protocol-neutral set of options that attach NATS Services metadata to any
protobuf `service` (`ServiceOptions` fields `version`, `description`, `metadata`,
`content_type` and `subject_layouts`) and `rpc` method (`MethodOptions` fields
`endpoint_subjects` and `metadata`). Its own
example is a generic `OrderService`. This shared mechanism has no [ADR](../glossary/adr) governing
what it means on the wire.

NATS Services (NATS micro,
[ADR-32](https://github.com/nats-io/nats-architecture-and-design/blob/main/adr/ADR-32.md))
already provides the RPC substrate a protobuf service needs: request/reply,
queue-group load balancing, discovery (`$SRV.PING|INFO|STATS`), versioning,
per-endpoint stats, and a standard error channel (`Nats-Service-Error`,
`Nats-Service-Error-Code`). This ADR binds annotated protobuf services to that
substrate as one shared rule, the protobuf-family sibling of
[ADR#0011](./0011-jsonrpc-over-nats-binding.md).

This is a naming binding, not a protocol tunnel. It borrows gRPC's *idiom*
(method-in-path routing, canonical status semantics) so the shape is familiar. It
does not run gRPC: there is no HTTP/2, no gRPC framing, and no gRPC library on the
path. The [transport](../glossary/transport) is core NATS; the RPC semantics are NATS micro.

## Decision

### 1. An annotated protobuf service is a NATS micro service

A protobuf `service` carrying `option (trogon.nats.micro.v1alpha1.service)` is
registered as one NATS micro service. Each `rpc` has one handler, registered
as a micro **endpoint** on each distinct subject for that method.
`ServiceOptions.version`, `description`, and `metadata` populate the service's
discovery record; `MethodOptions.metadata` populates the endpoint's. The proto
`service` is the canonical wire contract, and the registered micro service must
expose exactly its methods as endpoints.

### 2. A server binds every route and a client selects one

Resolve subjects using the original protobuf names and case. An empty
`endpoint_subjects` list inherits the service's `subject_layouts`. An empty
layout list or `SUBJECT_LAYOUT_UNSPECIFIED` uses the binding's default,
normally the prefix, service and method. Reject unknown layouts.

| Routing option | Concrete subjects |
| --- | --- |
| `SUBJECT_LAYOUT_PREFIX_SERVICE_METHOD` | `<prefix>.<service>.<method>`, with the protobuf package as the default prefix |
| `SUBJECT_LAYOUT_PACKAGE_METHOD` | `<package>.<method>`, independent of the configured prefix |
| Nonempty `endpoint_subjects` | Exactly the listed subjects, replacing all derived routes for the method |

Validate every address before registration. TrogonAI requires 2 to 16
nonempty tokens and at most 256 UTF-8 bytes per subject. Reject wildcards,
whitespace and control characters. Subscribe once per distinct subject
and reject collisions between methods in the same routing namespace.
Grant permissions for each active route. Method metadata and the request
and reply message types are the same on every route.

Use the sole distinct subject automatically. When several remain, the
client must explicitly choose one by value. Reject an ambiguous or undeclared
choice before publishing. The list order carries no preference. Publish the
request once and never retry it on another subject after a timeout.

The request and reply payloads carry the corresponding protobuf messages.
The service descriptor determines the message types. An unknown method has
no subscription.

### 3. Success and error discriminate on the micro error header

A reply is an error if, and only if, `Nats-Service-Error-Code` is present. That
header is also the decode rule for the body: when it is absent the body is the
method's response message; when it is present the body is one **complete**
serialized
[`google.rpc.Status`](https://github.com/googleapis/googleapis/blob/master/google/rpc/status.proto)
(`code`, `message`, and `details` together), encoded per the negotiated
`Content-Type` under the same rule as any other payload (section 4). The body is
never a fragment of `Status`: `details` is a `repeated google.protobuf.Any` field
*inside* the one `Status` message and is never serialized on its own.

The micro error headers are copies of two `Status` fields, not replacements for
them; the fields stay in the body so the payload is self-contained:

| `google.rpc.Status` field | Header mirror | Rule |
| --- | --- | --- |
| `code` | `Nats-Service-Error-Code` | The canonical [`google.rpc.Code`](https://github.com/googleapis/googleapis/blob/master/google/rpc/code.proto) numeric value; never `OK` (0) |
| `message` | `Nats-Service-Error` | The developer-facing description |
| `details` | none | [`google.rpc` error details](https://github.com/googleapis/googleapis/blob/master/google/rpc/error_details.proto) (`ErrorInfo`, `BadRequest`, `RetryInfo`, `QuotaFailure`, ...); read only by decoding the body |

The duplication is deliberate. The headers exist so middleware can route on the
subject and meter on the error header without decoding the body, exactly as
[ADR#0011](./0011-jsonrpc-over-nats-binding.md) requires for `Jsonrpc-Error-Code`;
the body exists so a client, a log
pipeline, or a dead-letter inspector holding only the payload still has the whole
error. The shared binding layer builds the headers and the body from one `Status`
value, so they agree by construction; on any disagreement the headers are
authoritative. Error codes use the canonical `google.rpc.Code` space; HTTP
familiarity comes from the canonical-to-HTTP mapping documented in `code.proto`,
not from a second vocabulary on the wire.

The micro error channel signals **service faults** such as malformed input,
timeouts and handler failures. A defined *application-level negative outcome*
from a successful execution belongs in the typed response body. This keeps
`num_errors` useful as a health signal. Each specializing ADR defines its own
outcome taxonomy over this rule.

### 4. Content type is negotiated from the service option

`ServiceOptions.content_type` governs the request and reply `Content-Type` header.
`CONTENT_TYPE_UNSPECIFIED` accepts both `application/protobuf` and
`application/json` on the same endpoints; `CONTENT_TYPE_PROTOBUF` or
`CONTENT_TYPE_JSON` restrict it. JSON is `google.protobuf.Any`-style canonical
JSON handled at the host edge (transcoded to and from protobuf via a
`FileDescriptorSet`); the authoritative contract remains protobuf, consistent with
[ADR#0009](./0009-protocol-buffers-wire-contracts.md).

### 5. Discovery, versioning, and scaling come from micro

Discovery (`$SRV.INFO/PING/STATS` and their `.<name>` and `.<name>.<id>`
variants), version reporting, and per-endpoint stats are provided by NATS micro,
so a service does not hand-roll a routing inventory. Endpoints subscribe on the
micro default queue group `q` so replicas share load; the queue group is
overridable at the service, group, or endpoint level.

For a single subject, the discovery endpoint name is the RPC name. For
multiple subjects, sort the distinct subjects by UTF-8 bytes and number
the endpoints from one, for example `Say-1` and `Say-2`. Adding a subject
can change these numbers. Clients select the advertised subject by value.

The Rust binding publishes faults directly to preserve the complete
`google.rpc.Status` body. These replies bypass the `async-nats` request
and error counters. Use broker observations to count calls across all
subjects when verifying delivery.

### 6. The binding is a shared layer

The subject derivation, content-type negotiation, error-channel mapping, and
discovery wiring are one shared component, not reimplemented per service. Domain
crates inject only what is domain-specific: the typed request and response
messages, the subject prefix, and any outcome taxonomy layered on the error rule.

## Invariants

- A reply is a service error if, and only if, `Nats-Service-Error-Code` is
  present. Never infer success or failure by structurally deserializing the body.
- An error reply's body is one complete `google.rpc.Status`, never a fragment of
  it, whose `code` and `message` match the micro error headers; the headers are
  authoritative on disagreement. The code space is canonical `google.rpc.Code`,
  never `OK` (0) on an error reply.
- The method is carried by the subject; the request message type is a property of
  the endpoint, never parsed from the subject.
- The registered micro service exposes exactly the annotated `service`'s methods
  as endpoints.
- `Content-Type` is authoritative for payload encoding and is constrained by
  `ServiceOptions.content_type`.
- The authoritative message contract is protobuf; JSON is an edge encoding.

## Alternatives Considered

### Carry protobuf services over the JSON-RPC binding ([ADR#0011](./0011-jsonrpc-over-nats-binding.md))

Rejected: protobuf services are not JSON-RPC, so 0011's codec (envelope fields,
`Jsonrpc-*` headers, `id` semantics) does not apply.
[ADR#0011](./0011-jsonrpc-over-nats-binding.md) is scoped to the
JSON-RPC family by its own terms.

### Let each protobuf service invent its own NATS mapping

Rejected for the reason [ADR#0011](./0011-jsonrpc-over-nats-binding.md) exists:
independent mappings diverge, disagree on
success-versus-error, and lose structured errors. A single shared rule over the
shared options proto prevents that.

### Run real gRPC (HTTP/2) tunneled over NATS

Rejected: NATS is the transport under [ADR#0003](./0003-ai-protocol-transport-taxonomy.md),
and NATS micro already supplies request/reply, discovery, and error semantics.
Tunneling a second transport inside NATS adds framing and a dependency for no
gain. gRPC is referenced only as a naming idiom.

## Consequences

- First-party protobuf services get one discoverable, versioned, load-balanced
  NATS surface without hand-rolling routing or error signaling.
- Routing and health metering happen on the subject and the standard micro error
  header without decoding protobuf payloads.
- The `trogon.nats.micro.v1alpha1` options proto now has a governing wire
  contract; annotating a service is sufficient to define its NATS binding.
- Future first-party service APIs inherit this binding; specializations (for
  example decider commands) are defined in their own ADRs.

## References

- [`trogon.nats.micro.v1alpha1` options](https://github.com/TrogonStack/trogon-proto/blob/main/proto/trogon/nats/micro/v1alpha1/options.proto)
- [NATS Service API (ADR-32)](https://github.com/nats-io/nats-architecture-and-design/blob/main/adr/ADR-32.md)
- [`google.rpc.Status`](https://github.com/googleapis/googleapis/blob/master/google/rpc/status.proto),
  [`google.rpc.Code`](https://github.com/googleapis/googleapis/blob/master/google/rpc/code.proto),
  and [`google.rpc` error details](https://github.com/googleapis/googleapis/blob/master/google/rpc/error_details.proto)
- [ADR#0003: AI Protocol Transport Taxonomy](./0003-ai-protocol-transport-taxonomy.md)
- [ADR#0009: Protocol Buffers Wire Contracts](./0009-protocol-buffers-wire-contracts.md)
- [ADR#0011: JSON-RPC over NATS Binding](./0011-jsonrpc-over-nats-binding.md)
