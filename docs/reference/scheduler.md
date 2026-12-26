# Scheduler library contract

The Rust library separates command handling, timer processing and queries.
An embedding process runs one active execution processor and a wakeup recorder.
Run them through `leadership::run_as_leader`, which holds a NATS lease so that
only one process owns a scheduler store at a time. Every host of one account
has to use the same lease.
[Run the T3 Code scheduler](../how-to/run-t3code-scheduler.md) for a standalone
host with the prefix `t3code.scheduler.v1` that reads from JetStream KV or
Postgres.

## Commands and ownership

Enable the `command-host` feature on `trogon-scheduler`. Use
`ScheduleCommandHost::subscribe` and run the returned host with `serve`.
Bind a dedicated prefix in one tenant's NATS account. Grant each caller
publish access only to its own
`{prefix}.{kind}.{id}.DeciderService.Decide` subject. Restrict direct access
to event streams, wakeups, snapshots and projections to trusted services.

The host derives the principal from the delivered subject. Use the mapped
principal ID from [ADR 0082](../adr/0082-bus-principal-from-subject-and-edge-proof-of-possession.md).
`ScheduleOwner::from_principal` takes the first eight bytes of SHA-256 over
the UTF-8 string `kind:id`. `schedule_id(number)` appends the caller's unsigned
64-bit number in big-endian order. The resulting 16 bytes form a UUID, and the
schedule ID is `sch_` followed by that UUID in lowercase hyphenated form,
such as `sch_0191a4f2-7c1e-7b3a-9d2f-5e6a7b8c9d0e`. Allocate a fresh number
for every edit. Remove the previous schedule before creating its replacement.

Commands and queries must use the `sch_` form. The scheduler refuses a bare
UUID as an invalid request. New events, replies, query results and delivery
headers also carry the `sch_` form. Stream subjects and projection keys use the
32 lowercase hex digits of the UUID. Events recorded before the prefix was
introduced keep the bare form and remain readable.

Board schedule IDs also start with `sch_`, but a ULID follows the prefix. The
scheduler rejects them, and Board rejects scheduler IDs.

The host checks ownership for every command. Its subject policy must also
permit the exact delivery target and any sampling source on creation.
Use `get_schedule_for_owner` and `list_schedules_for_owner` with the verified
principal's owner for KV or Postgres queries. Unscoped reads are trusted
administrative operations. A pending wakeup can still be recorded during a
pause, but the paused view has no next run.

Send a protobuf `DecideRequest` with `Content-Type: application/protobuf`.
Pack `CreateSchedule`, `PauseSchedule`, `ResumeSchedule` or `RemoveSchedule`
in the command's `Any`. On retry, reuse the command UUID, command type,
command bytes and expected revision for that schedule. The host recovers
the original acceptance from retained events. Omitting the UUID creates a
fresh command. A successful reply contains `DecideResponse`. The presence
of `Nats-Service-Error-Code` identifies a `google.rpc.Status` error body.
See [ADR 0057](../adr/0057-decider-command-nats-binding.md).

## Owner-scoped queries

`ScheduleQueryHost` binds the following methods under the same
`{prefix}.{kind}.{id}` as the command host. Use the protobuf messages from
`trogonai.scheduler.schedules.queries.v1` with the same content type and
error handling as commands.

| Method | Request | Reply |
| --- | --- | --- |
| `ScheduleQueryService.GetSchedule` | `GetScheduleRequest` with `schedule_id` | `GetScheduleResponse` with `schedule` and `message`, or `NOT_FOUND` |
| `ScheduleQueryService.ListSchedules` | `ListSchedulesRequest` | `ListSchedulesResponse.schedules` |

Only the principal's own schedules are visible. A foreign ID and a missing ID
return the same error. Both methods describe a schedule with the same summary.

| Summary field | Meaning |
| --- | --- |
| `schedule_id` | ID in the `sch_` form |
| `enabled`, `completed` | Whether the schedule can still fire, and whether it has run to its end |
| `next_occurrence_at`, `last_occurrence_at` | Planned and most recent occurrence, when there is one |
| `every_starts_at` | Start time of an interval schedule that has one |
| `schedule` | Timing definition recorded at creation, with its catch-up window. A timezone carries the IANA database release the scheduler validated it against. |
| `delivery` | Delivery definition recorded at creation: subject, TTL and sampling source |

`GetScheduleResponse.message` holds the payload and headers recorded at
creation. `ListSchedules` omits both. With a sampling source, the message
is what the schedule recorded, not what a delivery carries. Replies from
schedulers that predate `schedule`, `delivery` and `message` leave them unset.

The read model can lag an accepted command while its projection catches up.
Lists are unpaginated. If a reply exceeds the broker's payload limit the caller
receives `RESOURCE_EXHAUSTED`. Use `GetSchedule` for individual IDs. When the
read model cannot be reached the caller receives `UNAVAILABLE`.

`ScheduleQueryHost::subscribe` takes a `ScheduleReadModel`, which is the
JetStream KV bucket or, with the `postgres` feature, a
`PostgresSchedulesProjection`. Ownership, refusals and replies are the same for
both, with these differences in what Postgres can hold.

- Postgres keeps timestamps to the microsecond.
- A schedule with a value Postgres cannot store, such as a NUL character in its
  content type, is logged and left out. Its timers and deliveries are unaffected.

`SchedulesProjector` fills the Postgres read model. Call `catch_up` before
answering queries, then `run`, and call `catch_up` again whenever `run` returns.
`catch_up` rebuilds the read model when its checkpoint does not match the event
stream, for example after the stream was recreated.

## Delivery and recovery

[ADR#0113](../adr/0113-scheduler-recurrence-and-jetstream-wakeups.md) explains
why Trogon calculates each due time and uses a one-shot JetStream timer,
including how it recovers missed intervals after an outage.

Use NATS 2.14 or later. The command store provisions `SCHEDULER_EVENTS` on
`scheduler.schedules.events.>`. Consume it with
`scheduler_execution_consumer_config()`. Construct the processor with
`ScheduleProcessor::from_jetstream`, a checkpoint KV bucket and an execution
stream covering `scheduler.schedules.execution.v1.>` with message scheduling
enabled. `ExecutionRuntime::provision` sets up the processor and the durable
wakeup recorder for all schedule kinds. The existing wakeup names preserve
durable subscriptions.

The target must be backed by JetStream for publish acknowledgements. Enable
per-message TTL on the target stream for deliveries with a TTL. A
`latest_from_subject` source must be in the execution stream with direct
reads enabled. The scheduler samples the latest payload on each dispatch
attempt and keeps the scheduled headers. A failed read retries the dispatch.

| Header | Meaning |
| --- | --- |
| `Trogon-Schedule-Id` | Immutable schedule ID |
| `Trogon-Schedule-Occurrence-Sequence` | Sequence within the schedule, starting at 1 |
| `Trogon-Schedule-Occurrence-At` | Intended UTC instant in RFC 3339 format |
| `Trogon-Schedule-Occurrence-Expired` | Present with value `true` when lateness exceeds the window |

Deduplicate on schedule ID and sequence. Compare the UUID in the schedule ID,
not the header text: a delivery retried across the upgrade that introduced the
`sch_` prefix can arrive once in each form. The scheduler records each slot
before dispatch and uses the intended instant to advance a fixed interval.
After an interruption, overdue slots can arrive in quick succession as each
recorded occurrence arms the next one. A retry keeps its recorded expiry.

Set `Schedule.catchup_window` to a nonnegative protobuf duration. With a
ten-minute window, a slot recorded exactly ten minutes late is still timely.
A later recording carries the expiry header. Zero permits no delay. Omission
keeps the five-minute grace for initial planning, including completing a
one-shot already five minutes overdue without sending it. A previously armed
slot recorded more than five minutes late carries the expiry header by default.

## Interval cadence

`Schedule.Every` carries an optional `starts_at` timestamp. Without it, an
interval is anchored at the instant the schedule is created, so recreating a
schedule moves its cadence. Clients that recreate schedules, such as on
owner changes or first opt-in, should set `starts_at` to a stable instant.

With `starts_at`, the occurrences are `starts_at + k * every` for `k >= 0`. The
first planned occurrence is the earliest slot that is not before the
schedule's creation time. The scheduler never invents slots earlier than
creation. A start in the past is valid and only fixes the phase. A start in the
future delays the first occurrence until that instant. `catchup_window`
applies as it does for any slot that becomes due while the schedule exists.
Occurrence timestamps and sequences follow the anchored slots.

The command host rejects a `starts_at` outside the protobuf timestamp range
(years 0001 to 9999) with `INVALID_ARGUMENT`. Schedules, events and
checkpoints written without `starts_at` keep their creation-anchored cadence.
