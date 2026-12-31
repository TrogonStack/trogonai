# Run the T3 Code scheduler

`t3code-scheduler` runs outside T3 Code. It stores schedules, answers NATS
requests and publishes a message when a task is due. The application that
owns the task still starts the work and records its outcome. The
[T3 Code task service](./run-t3code-tasks.md) can keep the task definitions,
run history and timers for it.

## Prepare a NATS account

Use NATS 2.14 or later with JetStream and persistent storage. Allocate a
dedicated account per tenant. The scheduler provisions its resources in
that account, so give the service access to manage its streams, KV buckets
and consumers. Reserve scheduler event, wakeup and KV subjects for the
service. Use separate credentials for each caller.

The service derives identity from the subject NATS delivers. For example,
for the service principal `service.west`, restrict the caller's publish
permissions to these request subjects.

```text
t3code.scheduler.v1.service.west.DeciderService.Decide
t3code.scheduler.v1.service.west.ScheduleQueryService.GetSchedule
t3code.scheduler.v1.service.west.ScheduleQueryService.ListSchedules
```

Allow the caller to subscribe to its reply inboxes and receive deliveries
for `t3code.due.v1.service.west.*`. For durable delivery, provision an
explicit-ack consumer on `T3CODE_DUE` with that exact filter. Give the
caller access to fetch and acknowledge only its own consumer. A plain
subscription receives live messages only. Keep stream management and
unfiltered reads out of caller permissions.

The service creates the following resources on first startup. Keep the
internal streams and buckets private to this account's scheduler.

| Resource | Purpose |
| --- | --- |
| `T3CODE_SCHEDULER_LEASE` | KV lease for the active service |
| `SCHEDULER_EVENTS` | Schedule event log consumed by `scheduler_execution_v1` |
| `scheduler_command_snapshots` | KV snapshots for command handling |
| `scheduler_schedules` | KV read model for get and list. Maintained even when queries [read from Postgres](#read-schedules-from-postgres). |
| `SCHEDULER_SCHEDULE_EXECUTION` | One-shot NATS timers and wakeups consumed by `scheduler_rrule_wakeup_v1`. Requires scheduling, direct reads and purge. |
| `SCHEDULER_SCHEDULE_STATE` | KV checkpoints for processing events |
| `SCHEDULER_WAKEUP_JOURNAL_V1` | KV recovery records for interrupted wakeups |
| `T3CODE_DUE` | File-backed deliveries with limits retention, per-message TTL support and publish acknowledgements |

Keep `no_ack` disabled on `T3CODE_DUE`. The scheduler waits for JetStream
to confirm each delivery before it advances the schedule checkpoint.
Set retention limits on `T3CODE_DUE` to cover the longest expected client
outage. By default, messages without a TTL stay in the stream even after
acknowledgement. Monitor available storage.

## Start the service

Set `NATS_URL` and point `NATS_CREDS` at the service credentials file.
Set `NATS_CA` if the server uses a private certificate authority. The
shared NATS client enables TLS by default. Use `NATS_TLS_DISABLED=true`
only for an isolated local broker without TLS.

From the repository root, run

```sh
cd rsworkspace
mise exec -- cargo run --locked -p t3code-scheduler
```

Run one replica with a stop-before-start rollout. The service takes a
JetStream KV lease before bringing the read model up to date. A competing instance
exits. If renewal fails, the process stops serving requests and processing
timers. Configure your supervisor to restart it after failure. A crash can
leave the lease held for up to 30 seconds.

When you upgrade from a release that wrote bare UUID schedule IDs, first deploy
consumers that accept the `sch_` form in replies, events and delivery
headers. Do not roll back once the new release has started. As soon as it
processes events, it writes checkpoints, timers and events that the older
release cannot read, even when no new command has arrived. After a rollback, a
resumed schedule can stay unarmed, and one unreadable timer stops the older
release from processing any timer. Fix problems by deploying a newer release.

Later releases refuse a bare UUID in commands and queries. Before you deploy
one, update every caller to send the `sch_` form and let the callers finish
their unconfirmed commands. A caller that still sends bare UUIDs cannot create,
change or read any schedule, but its recorded schedules keep running.

## Read schedules from Postgres

`GetSchedule` and `ListSchedules` read from JetStream KV by default. To answer
them from Postgres, set the following variables before you start the service.

| Variable | Value |
| --- | --- |
| `TROGON_SCHEDULER_READ_MODEL` | `nats-kv` (default) or `postgres`. The service refuses to start with any other value. |
| `TROGON_SCHEDULER_POSTGRES_URL` | Connection URL starting with `postgres://` or `postgresql://`. Required with `postgres` and ignored otherwise. |

The URL carries a password, so pass it from your secret store. The service does
not log it. The connection verifies the server's certificate and host name. Add
`sslrootcert=<path>` to the URL if a private certificate authority signed the
certificate. Use `sslmode=disable` only for an isolated local database without
TLS. The service refuses every other `sslmode` except `verify-full`.

Create one database per tenant account and do not share it with another
scheduler. The tables do not record the account, so two accounts in one database
would overwrite and delete each other's schedules, and callers with the same
principal could read them. Grant the database user permission to create and alter
tables, because the service applies its own migrations.

At startup the service connects, applies migrations and folds the recorded events
into Postgres before it answers queries. It refuses to start when the database
cannot be reached. The first start against an empty database replays the whole
event log. The service rebuilds the tables in the same way when they were filled
from another event stream, for example after you recreate the NATS account.

After startup, Postgres follows the event log asynchronously. A read right after
an accepted command can still return the previous state or `NOT_FOUND`, so retry
such a read. If Postgres becomes unavailable, queries answer `UNAVAILABLE`, while
commands, timers and deliveries continue. The service logs a warning, retries with
delays of up to 30 seconds and resumes where it stopped.

The service keeps the KV read model current as well, so you can switch back to
`nats-kv` with a restart.

## Schedule a delivery

For Node, follow `tsworkspace/packages/proto/README.md` to generate the
bindings from the same revision as the service.

Use the [scheduler contract](../reference/scheduler.md) to derive the
schedule ID and pack a create command. For the example principal, use a
target such as `t3code.due.v1.service.west.task1`. The final token identifies
the task. The service accepts only the caller's own delivery subjects and
disables source sampling. Set a ten-minute catch-up window explicitly for
T3 Code tasks.

For interval tasks, set `Every.starts_at` to a stable instant, such as the
task's original start. Recreating a schedule with a fresh ID then keeps the
cadence, instead of restarting it from the moment of creation. See
[Interval cadence](../reference/scheduler.md#interval-cadence).

Use `GetSchedule` to look up the next due time. When a message arrives,
deduplicate by schedule ID and occurrence sequence. Persist the run or
missed-run decision before acknowledging the message. Acknowledging first
can lose work if the application stops.

## Investigate an interrupted wakeup

If the service logs `scheduler wakeup requires manual review`, use the
logged subject and stream sequence to identify the wakeup. Compare the
record in `SCHEDULER_WAKEUP_JOURNAL_V1` with the schedule's history in
`SCHEDULER_EVENTS` before intervening. The scheduler stops redelivery of
that wakeup, preserves its journal entry and continues processing other
schedules.

## Verify the wire contract locally

Install the TypeScript workspace dependencies and start Docker. Run the
following from the repository root. The test starts its own broker and
service and uses a Node client to send requests and receive a delivery.

```sh
cd rsworkspace
mise exec -- cargo test --locked -p t3code-scheduler --test service node_client -- --ignored
```
