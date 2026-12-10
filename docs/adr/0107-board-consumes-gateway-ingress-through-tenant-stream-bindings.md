---
number: "0107"
slug: board-consumes-gateway-ingress-through-tenant-stream-bindings
status: draft
date: 2026-12-09
---

# ADR#0107: Board Consumes Gateway Ingress Through Tenant Stream Bindings and Board-Owned Location Bindings

## Context

`trogon-gateway` verifies provider deliveries and publishes them to JetStream.
It deliberately carries no workflow, agent, prompt, filter, or coalescing
dependency. Board currently receives provider traffic through the TypeScript
connector's HTTP compatibility surface, which makes Board's inbound path a
second, provider-aware admission layer beside the gateway.

Board already runs one service deployment per tenant NATS account, stores its
authoritative facts in `BOARD_EVENTS`, and executes business writes through
deciders. The gateway's source configuration gives each integration a
`{source}/{integration_id}` identity, a subject prefix, and a stream name.
Those values are deployment facts, not Board business facts. A Board
deployment needs an explicit list of the gateway streams it consumes, while a
tenant needs a Board-owned mapping from a provider location to a board.

## Decision

### 1. Tenant configuration supplies streams; Board state supplies location mappings

A Board tenant deployment is configured with the gateway stream bindings it
consumes. Each binding names the source, integration id, stream name, subject
prefix, durable consumer name, and connector workload id. Tenant isolation
comes from the tenant's NATS credentials and streams; a binding can only name
a stream visible in that account.

Inside the tenant, an event-sourced Board binding maps a provider location to
a board. The location is a typed value: a Slack team and channel, or a GitHub
repository id. The integration identity is part of the key, so the same
provider location in two integrations cannot collide. The binding aggregate's
stream id is a deterministic hash of the integration and location, and its
events are written through `CommandExecution` like every other Board fact.

Only a caller with current Board management authority can bind or unbind a
location. The gateway never learns a board id and never writes this mapping.
This keeps provider routing under the tenant's control while leaving the
gateway a dumb ingress.

### 2. A source translator produces commands; a generic runtime owns delivery

Each configured gateway stream gets one durable pull consumer with explicit
acknowledgement. The consumer name is configuration, so a restart resumes the
durable's ack floor. A newly created durable starts at new deliveries; an
operator who needs historical replay can create or reset the durable
deliberately rather than having a new Board deployment replay retained
traffic by accident.

A source implementation provides these operations:

- Translate one `GatewayDelivery` into zero or more `TranslatedCommand` values.
  Each command names the provider location it belongs to and carries the
  source-specific command value.
- Execute one translated command through `CommandExecution`, using the
  supplied `CommandId` and connector `Caller`.

The runtime resolves each command's location through the Board-owned binding
before execution. An unbound location produces no Board write and is
acknowledged after the rest of the delivery settles. The runtime resolves the
configured connector workload for the integration and target board through
the normal tenant membership authority, then passes that `Caller` to the
source executor. A source cannot choose another connector identity.

The gateway delivery id is the command identity. `Nats-Msg-Id` is the default
source of that id, with an optional configured delivery-id header as a
fallback for a source that does not set it. Because provider delivery ids are
not necessarily UUIDs, the runtime derives a UUIDv5 command id from a
domain-separated encoding of source, integration, delivery id, and command
index. The same delivery and command order therefore produce the same command
ids on every redelivery. The source executor must pass the supplied id to
`CommandExecution::with_command_id`; the runtime treats a duplicate event id
or an `AlreadyApplied` command outcome as already settled.

The runtime acknowledges only after every command in the delivery has
settled. A transient failure is negatively acknowledged with a bounded delay
and retried. A malformed delivery, a source poison error, or retry exhaustion
is recorded through a separate poison decider, then acknowledged so it cannot
stall the consumer. Poison records carry identity, subject, reason, and a
payload digest, not the provider body. The runtime sends progress heartbeats
while a command runs and bounds redelivery with the consumer's `max_deliver`.

### 3. The TypeScript inbound path retires with the source implementations

Once the Slack and GitHub translators cover provider posts, edits, deletions,
reactions, labels, links, and Slack reply imports, Board removes the
provider-ingress HTTP routes under `/compat/vercel/sync/imports` and
`/compat/vercel/sync/slack/replies`, together with their request-only parsing
and admission modules. The `slack_inbound` queue and the connector import
journal are removed after their in-flight records have drained.

Outbound delivery stays where it is. Connector delivery state, delivery
receipts, source lookups, and watcher/inbox leases remain because they serve
Board-to-provider delivery and compatibility reads, not inbound provider
admission. Modules shared with outbound delivery are not removed merely
because an inbound caller went away.

### 4. Business facts go through deciders; job bookkeeping does not

Every Board business fact goes through a decider, including connector
delivery receipts such as the copy of a Board reply posted to Slack. A
background job's own operational bookkeeping does not: scanner cursors and
markers, short-lived locks, and quarantine of transport input the job could
not parse may live in plain JetStream KV. That bookkeeping must never be the
only record of something a Board read or decision depends on. Gateway poison
records keep their decider from section 2 because operators audit them.

## Consequences

- Board gains one generic ingress runtime and one binding decider instead of a
  provider-specific HTTP admission stack.
- A gateway redelivery can repeat command execution after a lost
  acknowledgement, but deterministic event ids and source idempotency make
  the repeat settle without a second business effect.
- Binding changes and poison records are auditable Board events. Gateway
  stream coordinates remain deployment configuration and do not pollute the
  business model.
- Operators must provision the connector workload in the tenant and grant it
  the Board permissions its source commands need. Board refuses to invent a
  caller when that workload is not a current tenant member.

## Open Questions

- What retention and operator surface should poison records have once an
  operator has inspected them?
- Should a future migration tool support replaying a retained gateway stream
  into a newly created durable, with an explicit operator confirmation?
- Should the runtime grow keyed per-location sequencing, or should a source
  own that policy? The foundation processes one delivery at a time per
  consumer, so a negatively acknowledged delivery can retry after later
  messages from the same provider location.

## References

- [Gateway Webhooks](../reference/gateway-webhooks.md)
- [Board architecture](../architecture/board.md)
- [ADR#0027: Declared Subject Scope for Decider Stream Resolution](./0027-decider-multi-tenancy-primitive.md)
- [ADR#0045: Aggregate-Oriented Module Layout for Event-Sourced Services](./0045-event-sourced-service-module-layout.md)
- [ADR#0057: Decider Command NATS Binding](./0057-decider-command-nats-binding.md)
- [ADR#0082: Inside the Bus the Principal Is Derived from the Subject](./0082-bus-principal-from-subject-and-edge-proof-of-possession.md)
