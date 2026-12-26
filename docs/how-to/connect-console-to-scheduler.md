# Connect the Console to the scheduler

The Console's schedule screens use sample data by default. Follow these steps
to make them list, create, pause, resume and remove schedules in a running
`t3code-scheduler`.

Only the Console dev server on your own machine hosts this connection, as it
does for the Agent Vault. A deployed Console does not serve the schedule
screens.

::: warning The browser cannot use this connection yet
The dev server answers page requests by redirecting them to the signed-in
Console and refuses everything else with `404`, including `/__console/scheduler`.
The signed-in Console does not host the connection either. Until one of them
does, live mode reports `BRIDGE_UNAVAILABLE`.
:::

## Before you start

- [Run the T3 Code scheduler](./run-t3code-scheduler.md). Use a release that
  reports each schedule's timing and delivery. With an older one the Console
  asks you to upgrade as soon as you have a schedule to show.
- Create NATS credentials for the Console in the scheduler's account.
- Install the dependencies in `tsworkspace` with `pnpm install`.
- To act as the person signed in to the Console, have a Console relay running.

## Grant the NATS permissions

The dev server sends requests to the scheduler on behalf of whoever is signed
in. Allow its credentials to publish to these subjects only:

```text
t3code.scheduler.v1.person.*.DeciderService.Decide
t3code.scheduler.v1.person.*.ScheduleQueryService.GetSchedule
t3code.scheduler.v1.person.*.ScheduleQueryService.ListSchedules
```

Allow them to subscribe to `_INBOX.>` for the replies. They need no access to
JetStream, KV buckets or `t3code.due.v1.>`.

::: warning These credentials can act as any person
The scheduler takes the caller from the subject. Anyone who holds credentials
with the `*` can manage every person's schedules in the account. Keep the file
on the machine that runs the dev server. If one person uses it, replace the `*`
with that person's subject token.
:::

## Start the Console

Set `VITE_TROGONAI_SCHEDULER=service` to select the live scheduler, and tell the
dev server how to reach it:

| Variable | Purpose |
| --- | --- |
| `TROGONAI_SCHEDULER_NATS_URL` | NATS server of the scheduler's account. Required. |
| `TROGONAI_SCHEDULER_NATS_CREDS` | Path to the credentials file. Omit it only for a local broker without authentication. |
| `TROGONAI_SCHEDULER_SESSION_URL` | Origin of the Console relay that signs people in, without a path. |
| `TROGONAI_SCHEDULER_PRINCIPAL_ID` | Local development only. Acts as this person without a sign-in. |
| `TROGONAI_SCHEDULER_TIMEOUT_MS` | How long to wait for each reply, from 1 to 120000. Defaults to 10000. |

Set exactly one of `TROGONAI_SCHEDULER_SESSION_URL` and
`TROGONAI_SCHEDULER_PRINCIPAL_ID`.

For example, against a local broker:

```sh
cd tsworkspace/apps/console
VITE_TROGONAI_SCHEDULER=service \
TROGONAI_SCHEDULER_NATS_URL=nats://127.0.0.1:4222 \
TROGONAI_SCHEDULER_PRINCIPAL_ID=alice \
mise exec -- pnpm dev
```

The schedule page shows who you are signed in as. With a relay, use the relay's
hostname for the Console, because the browser sends the session cookie only to
that host.

## Create a schedule

Choose the timing and the message, then type a **Task name**. The scheduler
delivers a person's messages only to `t3code.due.v1.person.<token>.<task name>`,
so the form fixes the first part. The task name is one NATS token: up to 128
ASCII characters without dots, wildcards or spaces.

`<token>` is the person's id when it can be a NATS token, and `~` followed by a
hash of it otherwise. An email address always becomes a hash.

Your consumer reads from that subject. See
[Run the T3 Code scheduler](./run-t3code-scheduler.md#prepare-a-nats-account) to
set up a durable one.

## Know the limits

- Schedules belong to a person, not to a project. Every project in the Console
  shows the same ones.
- The scheduler always refuses to sample a message from another subject, so the
  form does not offer it.
- A request to the dev server can hold at most 512 KiB, which limits the size of
  a message.
- A change can take a moment to show. The Console waits up to five seconds for
  it, then refreshes the open page every 15 seconds.

## When something is wrong

| What the Console shows | What to do |
| --- | --- |
| `SIGNED_OUT` | Sign in to the Console relay named by `TROGONAI_SCHEDULER_SESSION_URL`. |
| `SERVICE_UNAVAILABLE`, not configured | Set `TROGONAI_SCHEDULER_NATS_URL` and restart the dev server. |
| `SERVICE_UNAVAILABLE`, could not be reached | Check that NATS and the scheduler are running and that the credentials file is valid. |
| `SERVICE_TIMEOUT` or `NOT_CONFIRMED` | Check that NATS is still running and that the permissions above are in place. After `NOT_CONFIRMED`, look at the list before you repeat the change, because the scheduler may have accepted it. |
| `BRIDGE_UNAVAILABLE` | See the warning at the top. Otherwise read the output of the dev server, which names a setting that is missing or conflicts with another. |
| `SCHEDULER_TOO_OLD` | Upgrade the scheduler. |
| `PRINCIPAL_UNAUTHORIZED` | The schedule id or the subject belongs to someone else. Open the form again for a new id. |

See the [scheduler contract](../reference/scheduler.md) for how ids, ownership
and retries work.
