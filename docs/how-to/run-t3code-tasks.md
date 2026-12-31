# Run the T3 Code task service

`t3code-tasks` owns T3 Code's scheduled tasks. It records each task and its
runs, answers owner queries and keeps the
[T3 Code scheduler](./run-t3code-scheduler.md) holding each task's timer. It does
not run tasks. T3 Code still receives the due message, does the work and reports
the outcome.

## Prepare the NATS account

Use the same tenant account as the scheduler and start the scheduler first. It
creates `T3CODE_DUE`, which callers consume.

| Resource | Purpose |
| --- | --- |
| `T3CODE_TASK_EVENTS` | Task event log, on `t3code.tasks.events.v1.{kind}.{id}.{task-token}` |
| `T3CODE_TASKS` | KV read model, one row per task. Rebuilt from the events. |
| `T3CODE_TASKS_LEASE` | KV lease for the active service |
| `t3code-tasks-timers` | Durable consumer on the event log that drives the scheduler |

`{task-token}` is the task id's UUID as 32 lowercase hex digits. It is the same
token that ends the task's `t3code.due.v1.{kind}.{id}.{task-token}` subject.

Give the service access to manage the resources above, to reply to client
inboxes, to subscribe to `t3code.tasks.v1.>` and to publish
`t3code.scheduler.v1.*.*.DeciderService.Decide`. It sends every scheduler command
as the task's owner, so that publish permission lets it act on any owner's
schedules. Treat its credentials accordingly.

Grant each caller publish access only to its own request subjects. For the
principal `service.west`,

```text
t3code.tasks.v1.service.west.DeciderService.Decide
t3code.tasks.v1.service.west.TaskQueryService.GetTask
t3code.tasks.v1.service.west.TaskQueryService.ListTasks
```

To follow its tasks as they change, a caller needs a consumer on
`T3CODE_TASK_EVENTS` filtered to `t3code.tasks.events.v1.service.west.*`.
Provision it for the caller and grant only fetch and acknowledge on it. Keep
stream management and unfiltered reads out of caller permissions. Only the
service may publish `t3code.tasks.events.v1.>`. Events carry
prompts and launch settings.

## Start the service

Set `NATS_URL`, point `NATS_CREDS` at the service credentials file and set
`NATS_CA` for a private certificate authority. TLS is on by default. Use
`NATS_TLS_DISABLED=true` only for an isolated local broker.

```sh
cd rsworkspace
mise exec -- cargo run --locked -p t3code-tasks
```

Run one replica with a stop-before-start rollout. The service takes a JetStream
KV lease, so a competing instance exits, and a crash can leave the lease held for
up to 30 seconds. On a lost lease the process stops. Configure your supervisor to
restart it.

## Send commands

Commands use the same binding as the scheduler. Send a
`trogonai.decider.v1.DecideRequest` holding one of these messages from
`trogonai.t3code.tasks.v1alpha1`.

| Command | Effect |
| --- | --- |
| `CreateTask` | Creates a task. A task created disabled does not fire. |
| `UpdateTask` | Replaces the whole definition. Only a changed trigger replaces the timer. |
| `EnableTask`, `DisableTask` | Resume or pause the timer |
| `RemoveTask` | Removes the task and its timer. The id cannot be used again. |
| `BindTaskThread` | Sets the task's thread |
| `StartTaskRun` | Claims the single run slot, by hand or for a timer occurrence |
| `FinishTaskRun` | Records success or failure of the active run |
| `SkipTaskOccurrence` | Records a missed run |

A task id is written `tsk_<uuid>` and a run id `run_<uuid>`, with the UUID in
lowercase hyphenated form. Any other form is refused. Project and thread ids are
T3 Code's own and can be any text.

`CreateTask` also takes a `source_task_id`, T3 Code's own id for the task, such as
`scheduled-task:<id>`. The task id must be the UUIDv5 of that value in the
namespace `a4e8d9f2-6c1b-4f0e-9b57-3d2a81c6e5f4`, and any other pair is refused. The
same source id therefore always gives the same task, so repeating a create or an import
cannot duplicate one. The hash cannot be reversed, so the service records
`source_task_id` with the task, never changes it and returns it from `GetTask` and
`ListTasks`.

Times, time zones, task ids and run ids come from the caller. `launch` is stored and
returned as sent.

Refusals are `FAILED_PRECONDITION` with `ErrorInfo.domain`
`trogonai.t3code.tasks.v1alpha1` and one of `TASK_ALREADY_EXISTS`,
`TASK_REMOVED`, `TASK_NOT_FOUND`, `TASK_ALREADY_ENABLED`,
`TASK_ALREADY_DISABLED`, `TASK_THREAD_ALREADY_BOUND`, `TASK_DISABLED`,
`RUN_ALREADY_ACTIVE`, `RUN_ID_ALREADY_USED`, `RUN_NOT_ACTIVE`,
`OCCURRENCE_STALE_SCHEDULE` or `OCCURRENCE_ALREADY_CONSUMED`.
`RUN_ID_ALREADY_USED` covers only the last finished run, so generate a unique id
for every run.

Reuse a `command_id` with the same command bytes and expected revision to retry.
A task answers a retry with the original acceptance while that command is among
its 64 newest. An older retry is decided again.

A task's revision also advances when the service records its timer status. Read
the task again before sending an `expected_revision`.

## Handle a due message

Send `StartTaskRun` with an occurrence built from the delivery's headers. No local
database is needed.

Leave out `expected_revision` on this command and on `SkipTaskOccurrence`. A revision
that has gone stale fails every identical retry, and the occurrence already protects
against a second run.

| `Occurrence` field | Header |
| --- | --- |
| `schedule_id` | `Trogon-Schedule-Id` |
| `sequence` | `Trogon-Schedule-Occurrence-Sequence` |
| `at` | `Trogon-Schedule-Occurrence-At`, parsed as RFC 3339 |

Acknowledge the message only after one of these outcomes.

- Accepted: acknowledge, do the work, then send `FinishTaskRun`.
- `OCCURRENCE_ALREADY_CONSUMED`, `OCCURRENCE_STALE_SCHEDULE` or `TASK_REMOVED`:
  acknowledge and do nothing. A delivery can outlive its task or timer.
- `RUN_ALREADY_ACTIVE` or `TASK_DISABLED`: send `SkipTaskOccurrence` and
  acknowledge once it is accepted or answers one of the three reasons above.

On a timeout, `UNAVAILABLE` or `ABORTED`, the command may or may not have been
recorded. Leave the message unacknowledged and resend the same bytes with the same
`command_id` until you get one of the outcomes above. A recorded command then
returns its original acceptance. If the message is redelivered meanwhile, keep
using the attempt you already have. A new `command_id` would answer
`OCCURRENCE_ALREADY_CONSUMED` for a run you own but never started.

Give each delivery you handle a random `command_id` and keep it only in memory.
Never derive it from the schedule id and sequence. A client that restarts would
then receive the original acceptance for a redelivered message and run the task
twice. With a new id it receives `OCCURRENCE_ALREADY_CONSUMED`.

Run only one live client for each owner. A run does not record which client
started it, so a second client would end the first one's work.

A run stays active until it is finished. When a client starts, it should read
`active_run` for each task and finish any run it no longer has as failed.

## Read tasks

`GetTask` returns the whole task and `ListTasks` returns summaries without the
prompt and launch settings. A missing task, a removed one and another owner's one
all answer `TASK_NOT_FOUND`. An accepted command is visible to the next
`GetTask`.

`timer_status` follows the accepted command. It is `pending` until the scheduler
holds the timer, `armed` once it does and `rejected`, with the scheduler's reason,
when it refused. Enabling or disabling an armed task does not return it to
`pending`, so the scheduler can lag briefly behind `enabled`. While the scheduler
is unavailable the service retries with delays of up to 15 seconds.

A rejected timer is retried when the task is next enabled, disabled or retimed.
Removing a task's timer is retried until the scheduler accepts it.

## Limits

- A source task id holds 1 KiB, a title 512 bytes, a prompt 64 KiB, `launch` 32 KiB encoded, a run
  error 4 KiB, and a project or thread id 256 bytes. An interval is between 60 seconds and 366
  days.
- `ListTasks` is not paged. A reply above the NATS payload limit answers
  `TASK_REPLY_TOO_LARGE`. It scans the keys of every owner.
- The event log is kept in full. Monitor storage.
- The contract is `v1alpha1` and can change between releases.
