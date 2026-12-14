# Scheduler library contract

The Rust library separates command handling, timer processing and queries.
An embedding process runs one active execution processor and a wakeup recorder.
The repository does not ship a standalone scheduler service.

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
64-bit number in big-endian order. The resulting schedule ID is a UUID
rendered as 32 lowercase hex digits. Allocate a fresh number for every edit.
Remove the previous schedule before creating its replacement.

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

## Delivery and recovery

[ADR#0113](../adr/0113-scheduler-recurrence-and-jetstream-wakeups.md) explains
why Trogon calculates each due time and uses a one-shot JetStream timer,
including how it recovers missed intervals after an outage.

Use NATS 2.14 or later. The command store provisions `SCHEDULER_EVENTS` on
`scheduler.schedules.events.>`. Consume it with
`scheduler_execution_consumer_config()`. Construct the processor with
`ScheduleProcessor::from_jetstream`, a checkpoint KV bucket and an execution
stream covering `scheduler.schedules.execution.v1.>` with message scheduling
enabled. Use `rrule_wakeup_consumer_config()` and `RRuleWakeupProcessor` for
all schedule kinds. The existing wakeup names preserve durable subscriptions.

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

Deduplicate on schedule ID and sequence. The scheduler records each slot
before dispatch and uses the intended instant to advance a fixed interval.
After an interruption, overdue slots can arrive in quick succession as each
recorded occurrence arms the next one. A retry keeps its recorded expiry.

Set `Schedule.catchup_window` to a nonnegative protobuf duration. With a
ten-minute window, a slot recorded exactly ten minutes late is still timely.
A later recording carries the expiry header. Zero permits no delay. Omission
keeps the five-minute grace for initial planning, including completing a
one-shot already five minutes overdue without sending it. A previously armed
slot recorded more than five minutes late carries the expiry header by default.
