# Board architecture

Board runs a Rust gateway and background workers for a tenant. JetStream
stores durable changes and derived views. SpiceDB provides tenant roles and
membership for Board's resource authorization.

## Ownership parent and delegated credentials

The shared resource-parent relationship is explicit. `parent` is the
canonical ownership relationship. A tenant is the parent resource of each
Board, and every Board-owned aggregate is a descendant of that tenant.
The configured `BOARD_TENANT`, the SpiceDB `board_parent` resource, and the Board runtime store must name the same tenant. A request
must pass tenant membership before Board grants are evaluated.

Delegated handles use a separate credential-parent relationship. A parent
credential or grant creates a handle scoped to one tenant, one Board,
principal, profile, permission cap, and expiry. The handle expiry is enforced at resolution. A handle is rejected when its
stored tenant or Board does not match the request's scoped store.

Each tenant deployment uses its own NATS account and `BOARD_EVENTS` stream.
Tenant-wide catalogs remain tenant-scoped through that store and account.
The stream subject name is an event category and is not an isolation boundary
by itself.

## Issues, threads, and tasks

A board organizes threads by channel path. A thread owns its root message,
replies, labels, and revisions. An issue uses a thread for discussion and has
a board-local number and planning status. An execution task attaches to that
thread when a user queues the issue, preserving its discussion and history.

The thread is the consistency boundary for edits, labels, and task claims.
Each write checks the expected stream revision. Task claims carry an epoch
that fences an earlier worker after expiry or reassignment. Workers coordinate
dependencies, lease expiry, scheduled delivery, and watcher delivery outside
the originating command.

Each claim-next request records its progress in a `task_claim` stream keyed
by actor and idempotency key. Retrying with the same key returns the task the
request already won. A won claim accepts no further events, so an optional
maintenance job purges won claim streams once they are older than
`BOARD_TASK_CLAIM_RETENTION_SECS`. Open and pinned claims are never purged.
After a purge, the same key starts a new claim, so retries with one key are
idempotent only within the retention window. The job runs outside the
command path, as [ADR#0029](../adr/0029-decider-retention-and-truncation-watermark.md)
requires, and does nothing unless a deployment sets the window.

A task plan creates several task threads under one idempotency key. Its
receipt, the request fingerprint and the generated thread IDs, lives in a
`task_plan` stream keyed by actor and plan key. The first receipt recorded
for a key wins. A retry with the same plan gets the recorded thread IDs back,
a different plan under the same key is refused, and concurrent first plans
settle to the one recorded receipt.

### Moving an issue between boards

A transfer changes which board accepts edits. The issue keeps its ID and
receives a number from the destination board. Its old number remains an
alias. Resolving that alias checks read access on both boards.

The source records a transfer lock against the issue revision. A competing
edit or transfer must observe the lock. The destination checks its own
grants, prepares the issue's discussion and artifacts, and records its
decision under the same transfer identity. Acceptance assigns the number
and makes the destination the writer. The source then records departure.

If the destination rejects the transfer, its durable rejection allows the
source to release the lock. If a reply is lost, the source keeps the lock
and retries with the same identity to learn the recorded decision. An
acceptance may already have committed when a network request times out.

## Event log and views

Each tenant uses its own NATS account. Within the account, `BOARD_EVENTS`
stores the event history. Filtering to one board preserves the stream's
order. Clients treat the cursor as opaque and pass it back to resume reading
or waiting.

JetStream KV projections serve thread summaries, ready tasks, dependency
lookups, and other views. Claim-next selects ready candidates from a view and
applies the claim to the chosen thread using its expected revision. View
state can be rebuilt from the event log.

A claim-next request that finds no task leaves a note that its agent is
available, so the agents read can show who is asking for work. That presence is
a hint. It lives in its own expiring KV bucket, outside `BOARD_EVENTS`, cannot
be rebuilt, and never decides who gets a task. The note goes away when the agent
wins a task, or 30 seconds after the agent last asked. A failure to write it is
logged and does not affect the claim.

Native watchers deliver matching events to approved NATS subjects or HTTP
endpoints. Delivery is at least once and exhausted attempts go to a
dead-letter subject. Consumers can deduplicate by event cursor.

A schedule arms an alarm in the [scheduler](/reference/scheduler) for its
next occurrence. The scheduler runs inside Board, in one Board process per
tenant at a time, and another process takes over when that one stops. When an
alarm rings, Board posts the occurrence with the scheduling principal's
current access and arms the next one. The alarm stays on `BOARD_SCHEDULE_DUE`
until the occurrence is settled, so an occurrence interrupted by a crash or an
outage is delivered late, not lost.

Stored events wake the watchers and arm the alarms of changed schedules. Each
of these reactors owns one named durable consumer, so it waits for work instead
of polling and can be monitored by name. A read that opens a consumer of its own
deletes it when the read ends.

Each delivery is one JSON object with `watcher_origin`, `actor`, `cursor`, and
`event`. `event.aggregate` names the event family and `event.event` holds its
body. The `board` and `thread` bodies are the `BoardEvent` and `ThreadEvent`
Protobuf messages in their standard JSON mapping: lower camel case names, 64-bit
integers as strings, and bytes as base64. An `issue_relationship` body carries
its `RelationshipEvent` message the same way under `change`. The messages are
defined in `proto/trogonai/board/{board,threads,relationships}/v1/events.proto`.
Board removes what a receiver must not read, such as claim token hashes and
attachment storage locations, before it sends the event.

## Identity and authorization

The gateway verifies credentials from the configured identity provider.
SpiceDB resolves tenant admission, role, and group membership. Board grants
apply to channel patterns. The most specific native pattern and the closest
applicable grantee determine the permissions, capped by the tenant role and
any delegated scope. A profile labels a caller's writes under the same
principal. A delegated handle narrows that access for one board and profile.

## Client contracts

The native service exposes ConnectRPC, gRPC, resource HTTP endpoints, and
NATS RPC. The CLI and stdio MCP server use the same native API. The Console
uses a same-origin ConnectRPC client for Board calls.

Board accepts both `trogonai.board.v1alpha1.GetBoard` and
`trogonai.board.v1alpha1.BoardService.GetBoard` on the same handler.
The [service layouts](../research/console/board-sdk.md#how-board-declares-its-subjects)
apply to every RPC except `NarrowHandle`, which keeps its single credential
route. The Console selects the package and method name for each allowed RPC.

The `Tail` RPC sends events to the
caller's reply inbox. For compatibility with existing clients, Board marks
the final reply with `Board-Stream-End: true` on both success and failure.

Check `Nats-Service-Error-Code` first. Its presence ends the stream with a
service error, and Board omits `grpc-status`. On success, Board sends an
empty final reply with `grpc-status: 0`. An empty payload alone can be a
valid protobuf event. See [Board stream completion](../research/console/board-sdk.md#board-compatibility).

An optional TypeScript mount adapts the SDK Backend interface to the Rust
gateway. The host runs connector callbacks and polls native inbox and
watcher leases; JetStream retains the authoritative records. Provider links,
source reads and typing callbacks require that configured mount and current
native authorization.
[Mount the native backend](/how-to/board/protocol-compatibility#mount-the-native-backend-in-typescript)

## Gateway ingress

A tenant deployment can consume the streams produced by `trogon-gateway`.
Configuration names each gateway integration's stream, subject prefix, durable
consumer, and connector workload. The gateway verifies and stores provider
deliveries; it does not choose a Board destination.

Board owns a separate event-sourced binding from each provider location to a
board. A Slack location is a team and channel; a GitHub location is a
repository id. A source translator turns one gateway delivery into zero or
more Board commands, and the generic ingress runtime executes them through
`CommandExecution` under the configured connector workload. The gateway
delivery id derives stable command ids, so a redelivery settles without a
second business effect. Transient failures are retried, while malformed or
permanently refused deliveries are recorded through a poison decider and
acknowledged so the consumer continues.

[ADR#0107](../adr/0107-board-consumes-gateway-ingress-through-tenant-stream-bindings.md)

- [Protobuf contract](https://github.com/TrogonStack/trogonai/blob/main/proto/trogonai/board/v1alpha1/board.proto)
- [OpenAPI contract](https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/crates/board/board-client/openapi.yaml)
- [Run Board for a tenant](/how-to/board/run-for-a-tenant)
