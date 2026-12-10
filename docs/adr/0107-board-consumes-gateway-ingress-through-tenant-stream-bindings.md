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
stall the consumer. The runtime sends progress heartbeats while a command
runs and bounds redelivery with the consumer's `max_deliver`.

### 3. Poison records are kept for a bounded time and operators can resolve them

A poison record carries the delivery identity, subject, reason, a payload
digest, and what replay needs: the delivery headers, the gateway stream
sequence, and the provider body when it is at most 256 KiB. A larger body is
not copied into `BOARD_EVENTS`; replay reads it back from the gateway stream
by sequence and checks it against the digest. The decider state never holds
headers or bodies, so its snapshot stays small. Once the record is written,
Board notes the stream position of the event that recorded it, so a replay
reads that one event instead of the whole integration history. A record whose
position was never noted falls back to reading the history.

Each record expires a fixed time after it is recorded. The default is 30 days,
and each tenant stream binding can set its own value. Expiry is decider state,
not a store side effect, in line with ADR#0029: an expired record stops being
listed at once, and a prune writes one expiry event per expired record. Board
prunes on a schedule, once an hour for each binding, and also prunes in the
same decision whenever it records, dismisses, or settles a replay. One
decision is one atomic append, so it prunes at most 500 records and leaves
room for its own event; the hourly sweep keeps pruning batches until none are
left. A delivery recorded again after its record expired always prunes that
earlier record in the same decision.

Expiry removes the record from decider state. It does not delete the event
that recorded the delivery. That event, with the kept headers and any inline
body, stays in `BOARD_EVENTS` for as long as that stream's own retention keeps
it.

Records written before retention existed have no expiry and are never pruned.
Dismissing one marks it resolved, which only hides it from the list; it stays
in state. Such a record also kept no delivery, so it cannot be replayed. To
act on one, dismiss it and recover the delivery from the gateway stream
directly.

Operators have three actions, exposed on the store next to binding and
unbinding:

- List returns the open records: not dismissed, not replayed, not expired.
- Dismiss marks an open record resolved without running it.
- Replay runs the kept delivery through the same translator, binding
  resolution, connector identity, and executor as live traffic. Each attempt
  uses command ids derived from the record and its attempt number, so it never
  collides with the original delivery's ids, and a replay interrupted before it
  settles reuses the same ids when it runs again. A successful attempt resolves
  the record. A failed attempt keeps the record open and replaces its reason
  with the new failure. A delivery that names a location with no Board
  binding, or whose body can no longer be read back or no longer matches its
  digest, is a failed attempt too, so the record stays open and can be
  replayed once the cause is fixed. The attempt number in the outcome event
  must be the record's next attempt, so two concurrent replays cannot both
  settle.

The ids of the record, dismiss, and replay-outcome commands include the time
the record was written. A delivery recorded again after its earlier record
expired is a new record, so its actions are not mistaken for repeats of the
earlier record's actions.

All three need the tenant management role held directly by the caller, the
same role a binding change needs. Replay also needs Board management on every
board the delivery writes to, checked before any command runs. A denied
replay records nothing.

### 4. Ordering is handled per source, not by shared keyed sequencing

The runtime does not sequence deliveries by provider location. Every imported
message carries a source version: the Slack message timestamp, or the GitHub
`updated_at` plus the pull request head sha. Board skips any import older than
the version it already holds, so a delivery that retries after later
deliveries from the same location cannot overwrite newer state.

The guarantee is only as fine as the source version. GitHub `updated_at` has
one-second precision, so two label changes on the same issue or pull request
within the same second carry equal versions. Board cannot order those two
from the version alone, and a delayed retry of the earlier one can win. Board
accepts this rather than adding a sequencer: each label delivery carries the
full label set, so the next label change on that issue or pull request, with
a newer version, replaces whatever set won. A reply that
arrives before its root retries until the root exists. If the root never
arrives within the retry budget, the reply becomes a poison record that an
operator can replay once the root is present.

### 5. The TypeScript inbound path retires with the source implementations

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
- Binding changes, poison records, dismissals, replays, and expiries are
  auditable Board events. Gateway
  stream coordinates remain deployment configuration and do not pollute the
  business model.
- Poison records past their retention are gone from state. The recording
  event stays in `BOARD_EVENTS` under that stream's retention, but Board no
  longer offers it for replay. An operator who needs a delivery after that
  must recover it from the gateway stream directly.
- Operators must provision the connector workload in the tenant and grant it
  the Board permissions its source commands need. Board refuses to invent a
  caller when that workload is not a current tenant member.

## Open Questions

- Should a future migration tool support replaying a retained gateway stream
  into a newly created durable, with an explicit operator confirmation?
- Should list, dismiss, and replay also get an RPC surface? Today they are
  store operations, like binding and unbinding.

## References

- [Gateway Webhooks](../reference/gateway-webhooks.md)
- [Board architecture](../architecture/board.md)
- [ADR#0027: Declared Subject Scope for Decider Stream Resolution](./0027-decider-multi-tenancy-primitive.md)
- [ADR#0029: Snapshot-Derived Retention Watermark for Decider Streams](./0029-decider-retention-and-truncation-watermark.md)
- [ADR#0045: Aggregate-Oriented Module Layout for Event-Sourced Services](./0045-event-sourced-service-module-layout.md)
- [ADR#0057: Decider Command NATS Binding](./0057-decider-command-nats-binding.md)
- [ADR#0082: Inside the Bus the Principal Is Derived from the Subject](./0082-bus-principal-from-subject-and-edge-proof-of-possession.md)
