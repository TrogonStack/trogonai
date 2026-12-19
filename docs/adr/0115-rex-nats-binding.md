---
number: "0115"
slug: rex-nats-binding
status: draft
date: 2026-12-09
---

# ADR#0115: Rex Terminal Server NATS Binding

## Context

The Rex terminal server exposes its control API on a local socket. A process
admitted to that socket acts with the full authority of the Rex OS account, so
the socket cannot be exposed to NATS callers directly. Callers need a typed,
authorized NATS surface for inventory, layout changes, screen reads, input,
program status, and the state events that let them maintain a current view of
a host.

Rex's control protocol is JSON over WebSocket, not JSON-RPC 2.0. Wrapping it in
a JSON-RPC envelope would add a second protocol without giving callers the
benefits of a typed contract. The adapter's own contract is first-party, so
[ADR#0016](./0016-protobuf-rpc-over-nats-micro-binding.md) applies: a Protobuf
service over NATS micro, with
[ADR#0014](./0014-command-and-query-naming.md) verb-plus-noun method names.

The binding must keep terminal data off durable subjects, make authorization
decisions before a Rex call, and give consumers a way to rebuild state after a
restart without presenting a partially updated projection as current.

## Decision

### Service and subject hierarchy

The service is `RexAdapter` in Protobuf package `trogonai.rex.v1`. The NATS
micro service version, the Rex API revision, the Protobuf schema version, and
the subject contract version are independent values. `v1` versions only the
subject layout.

Requests use Core NATS request/reply. The target, when present, is part of the
authorization surface:

```text
rex.v1.host.<host_alias>.requests.<kind>.<id>.RexAdapter.<Method>
rex.v1.host.<host_alias>.requests.<kind>.<id>.session.<session_key>.RexAdapter.<Method>
rex.v1.host.<host_alias>.requests.<kind>.<id>.window.<window_key>.RexAdapter.<Method>
rex.v1.host.<host_alias>.requests.<kind>.<id>.block.<block_key>.RexAdapter.<Method>
```

`<kind>.<id>` is the caller principal, not a request field. It is derived and
validated from the delivered subject under
[ADR#0082](./0082-bus-principal-from-subject-and-edge-proof-of-possession.md).
The adapter requires the payload's target id to match the subject target.

`<host_alias>` is a required, token-safe alias chosen by the operator. Rex's
`server.status.host_id` remains in payloads and in `GetHostStatus`, but never
becomes a subject token. This keeps routing under deployment control and avoids
depending on the stability of an identifier Rex assigns.

Durable normalized events use a separate root:

```text
rex.v1.host.<host_alias>.events.adapter.<event>
rex.v1.host.<host_alias>.events.session.<session_key>.<event>
rex.v1.host.<host_alias>.events.session.<session_key>.window.<window_key>.<event>
rex.v1.host.<host_alias>.events.session.<session_key>.block.<block_key>.<event>
rex.v1.host.<host_alias>.events.session.<session_key>.block.<block_key>.program_status.<event>
```

Best-effort live hints use `signals`, never the durable event root:

```text
rex.v1.host.<host_alias>.signals.heartbeat
rex.v1.host.<host_alias>.signals.screen_invalidated
```

The complete channel list, method-to-terminal mapping, payload references,
and header contract live in `proto/trogonai/rex/v1/asyncapi.yaml`, the
versioned location this ADR selects for the binding document required by
[ADR#0054](./0054-nats-protocol-binding-documentation.md). That document is
the channel-level authority; the `.proto` sources are the payload authority.

### Core NATS and JetStream have disjoint jobs

Requests, replies, input, screen reads, heartbeats, and screen-invalidation
hints use Core NATS. They are never captured by a stream and never replayed.

The only durable subject root is `rex.v1.host.*.events.>`, captured by the
operator-provisioned `REX_EVENTS` stream with `Limits` retention. The adapter
validates the stream and publishes to it, but does not silently create or
reconfigure it. The adapter waits for the JetStream publish acknowledgement
before applying an event to its projection. `Nats-Msg-Id` is the event's
deduplication id, not a request correlation token.

Heartbeats and screen invalidation can be lost without making a projection
incorrect. Lifecycle, cwd, child-exit, and program-status events are the
durable correctness path.

### Input and screen access is deny-by-default

`SendInput`, `SendKeys`, and `ReadScreen` require an explicit grant for the
caller principal on the target block, or on a deliberately authorized session
scope. Read-only dashboards receive status, inventory, snapshots, and events,
not screen contents.

The policy is enforced twice:

- NATS subject permissions prevent a caller from publishing an unauthorized
  method and target.
- The adapter checks the subject's principal, method, and target before
  decoding the request. A session grant can defer the decision until the
  handler decodes the session ID. The handler then checks the grant and
  verifies that the block belongs to that session before calling Rex.

The adapter also verifies that the reply inbox belongs to the principal derived
from the request subject. A request cannot direct a screen or input result to
another principal's inbox. `$SRV` discovery carries identity and capability
metadata only, never screens, input, or credentials.

### Every state lineage starts a new epoch

Every adapter start, Rex reconnect, or detected Rex event-sequence
discontinuity starts a new `state_epoch` and publishes
`adapter.state_reset`. Consumers discard the old projection, read
`GetStateSnapshot`, and resume an ordered consumer at
`host_revision + 1`, where `host_revision` is the JetStream stream sequence
reflected by the snapshot.

A durable `adapter.started` record describes a rebuild attempt. Rex may
disconnect while JetStream is acknowledging that record. Consumers MUST
confirm that `GetHostStatus` reports `LIVE` for the same `state_epoch`
and Rex instance before treating the adapter as ready. They MUST discard
a snapshot from a different epoch and retry from the current live epoch.
The adapter checks the connection generation again after acknowledgement
before making that epoch available to readers.

The first version has no persistent projection. A reconnect cannot resume a
stale in-memory view, and a publish failure marks the projection resyncing
rather than acknowledging state that was not stored. Rex's per-connection event
sequence and per-session view revision remain separate from the JetStream
host revision.

### One writer owns a host

Exactly one active adapter writer serves a host, enforced by deployment and
rollout configuration. The first version has no HA lease or fencing protocol.
A lease without fencing would not make two writers safe, so active/standby
support is deferred rather than implied.

### Retries follow idempotency, not delivery optimism

Only `OpenSession`, `OpenWindow`, and `OpenPane` carry caller idempotency keys.
The adapter namespaces those keys by verified principal and method before
passing them to the Rex create methods that accept idempotency keys.

The adapter never automatically retries a non-idempotent Rex call. In
particular, `SendInput`, `SendKeys`, and close operations have no automatic
retry or replay path, and a timeout has an unknown outcome. Reads may be
retried with bounded backoff. A state-conditional rename may be retried only
after the caller reads current state.

`SendKeys` requires a conformance fixture captured from the minimum supported
Rex `block.event` key payload before it is implemented.

### Secrets stay out of durable and diagnostic data

Screen contents, input text, keystrokes, paste content, terminal write
payloads, Rex reconnect tokens, and NATS credentials never enter streams,
logs, traces, or error details. Events carry normalized metadata only. Cwd
values and program-status text are treated as potentially sensitive and stay
within host-scoped read grants, encryption at rest, and retention limits.

Errors use the [ADR#0016](./0016-protobuf-rpc-over-nats-micro-binding.md)
service-error channel: `Nats-Service-Error-Code`, `Nats-Service-Error`, and one
complete `google.rpc.Status` body. `google.rpc.ErrorInfo` uses the
`trogonai.rex.v1` domain. A sanitized Rex error code may remain in metadata;
terminal content and policy rules that would help bypass authorization do not.

## Alternatives Considered

### Use Rex's host id in the subject

Rejected. The Rex host id belongs to Rex and is carried in payloads. An
operator-controlled alias makes the routing and permission surface explicit
and lets a deployment replace a host without silently changing every grant.

### Put input and screen reads on JetStream

Rejected. Persisting terminal input duplicates a non-idempotent effect and
creates a replay path for commands and secrets. JetStream carries only
normalized state events that are safe and useful to replay.

### Keep a projection warm across restarts

Deferred. A persistent projection needs a proven replay and fencing protocol.
A fresh state epoch plus an immutable snapshot is the simpler correctness
boundary for the first version.

### Wrap Rex in JSON-RPC

Rejected. Rex is not JSON-RPC, and the adapter's contract is first-party
Protobuf. The additional envelope would not improve routing, errors, or
payload compatibility.

## Consequences

- Callers use one typed Protobuf service for Rex, while routing, authorization,
  and replay are separated by subject root.
- A caller cannot reach input or screen data through a broad dashboard grant.
  Each such grant is explicit and target-scoped.
- Rebuilding state after restart is predictable: consumers observe an epoch
  reset, take a snapshot, and resume from its JetStream position.
- A timeout on input, close, or another non-idempotent call requires state
  inspection rather than a blind retry.
- Operators must provision `REX_EVENTS`, configure host aliases, and prevent
  concurrent writers through deployment configuration.
- The AsyncAPI document and the crate's Protobuf sources must change together.
  Payload message names in the document must match the crate's `.proto` files.

## References

- [ADR#0014: Command and Query Naming](./0014-command-and-query-naming.md)
- [ADR#0016: Protobuf RPC over NATS micro Binding](./0016-protobuf-rpc-over-nats-micro-binding.md)
- [ADR#0040: Contract Field Vocabulary](./0040-contract-field-vocabulary.md)
- [ADR#0042: NATS Trace Context and Message Path Tracing](./0042-nats-trace-context-and-message-path-tracing.md)
- [ADR#0054: NATS Protocol Binding Documentation](./0054-nats-protocol-binding-documentation.md)
- [ADR#0055: NATS Subject Design for JSON-RPC Protocol Bindings](./0055-nats-subject-design-jsonrpc-bindings.md)
- [ADR#0060: Session Query Contract Separate from Projection](./0060-session-query-contract-separate-from-projection.md)
- [ADR#0081: NATS TLS and Operator-Mode Admission](./0081-nats-tls-by-default-and-operator-mode-admission.md)
- [ADR#0082: Bus Principal from Subject and Edge Proof of Possession](./0082-bus-principal-from-subject-and-edge-proof-of-possession.md)
