# Connect the Console to the scheduler

The Console's schedule screens use sample data by default. Follow these steps
to make them list, create, pause, resume and remove schedules in a running
`t3code-scheduler`.

Only the local Console that [the provider demo](https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/crates/provider/trogon-provider-gateway/README.md#run-the-provider-demo-with-docker-compose)
runs in Docker Compose hosts this connection. It admits one operator, so its
configuration can say who that operator is in the scheduler. A Console behind a
relay or a trusted proxy does not serve the schedule screens, and refuses to
start when you configure the connection there.

## Before you start

- [Run the T3 Code scheduler](./run-t3code-scheduler.md). Use a release that
  reports each schedule's timing and delivery. With an older one the Console
  asks you to upgrade as soon as you have a schedule to show.
- Check that containers on your machine can reach the scheduler's NATS server.
- Decide the principal id under which the operator owns schedules, such as
  `alice`. Schedules that person already has appear in the Console.

## Create the NATS credentials

The scheduler takes the caller from the subject, so the subject contains the
operator's token. The token is the principal id itself when it has at most 64
visible ASCII characters, does not start with `~` and contains no `.`, `*` or
`>`. Otherwise it is `~` followed by a hash, which you can print:

```sh
mise exec -- node --input-type=module -e "
import { createHash } from 'node:crypto';
console.log('~' + createHash('sha256').update(process.argv[1]).digest('base64url'));
" alice@example.com
```

Create a user for the Console in the scheduler's account. Allow it to publish
to these subjects only, with the operator's token in place of `alice`:

```text
t3code.scheduler.v1.person.alice.DeciderService.Decide
t3code.scheduler.v1.person.alice.ScheduleQueryService.GetSchedule
t3code.scheduler.v1.person.alice.ScheduleQueryService.ListSchedules
```

Allow it to subscribe to `_INBOX.>` for the replies. It needs no access to
JetStream, KV buckets or `t3code.due.v1.>`.

::: warning Do not grant a wildcard in place of the token
Anyone who holds credentials for `t3code.scheduler.v1.person.*` can manage every
person's schedules in the account.
:::

Save the credentials file on the machine that runs the Console. On Linux, the
user with id `1000` in the container must be able to read it.

## Turn on the schedule screens

Enable these modules in `tsworkspace/apps/console/dashboard.toml`:

```toml
kind = "DashboardFeatures"

[spec]
enabled = ["provider-settings", "sample-dashboard"]
```

`provider-settings` handles sign-in. `sample-dashboard` serves the schedule
screens. Its other screens keep their sample data.

## Start the Console

Set these variables in the shell that starts the demo:

| Variable | Purpose |
| --- | --- |
| `TROGONAI_SCHEDULER_NATS_URL` | NATS server of the scheduler's account, as the container reaches it. Turns the connection on. |
| `TROGONAI_SCHEDULER_PRINCIPAL_ID` | The operator's principal id in the scheduler. Required. |
| `TROGONAI_SCHEDULER_NATS_CREDS` | Absolute path of the credentials file on your machine. Compose mounts it read-only. Omit it only for a local broker without authentication. |
| `TROGONAI_SCHEDULER_TIMEOUT_MS` | How long to wait for each reply, from 1 to 120000. Defaults to 10000. |

Keep passwords and tokens out of the URL, because `docker compose config` and
`docker inspect` print it.

For example, with a broker on the same machine under Docker Desktop or OrbStack:

```sh
export TROGONAI_SCHEDULER_NATS_URL=nats://host.docker.internal:4222
export TROGONAI_SCHEDULER_PRINCIPAL_ID=alice
export TROGONAI_SCHEDULER_NATS_CREDS="$HOME/console.creds"
mise run provider-demo:up
```

Keep the variables set whenever you start the demo again. Without
`TROGONAI_SCHEDULER_NATS_URL` the screens return to sample data.

Do not set `TROGONAI_SCHEDULER_SESSION_URL`. The Console checks its own sign-in
and refuses to start with it.

::: warning The principal applies to whoever is signed in
The Console checks on every request that its operator is signed in, then acts as
`TROGONAI_SCHEDULER_PRINCIPAL_ID`. The sign-in service does not confirm that the
two are the same person. Set an id that belongs to the operator.
:::

## Open the schedules

1. Open `https://localhost:8444/schedules`, or the port in
   `TROGONAI_LOCAL_CONSOLE_PORT`, and sign in.
2. Check the note at the top. It reads "Signed in as the operator of this
   Console" and names your principal id. If the note is missing, the screen shows
   sample data.

## Create a schedule

Choose the timing and the message, then type a **Task name**. The scheduler
delivers a person's messages only to `t3code.due.v1.person.<token>.<task name>`,
so the form fixes the first part. The task name is one NATS token: up to 128
ASCII characters without dots, wildcards or spaces.

Your consumer reads from that subject. See
[Run the T3 Code scheduler](./run-t3code-scheduler.md#prepare-a-nats-account) to
set up a durable one.

## Know the limits

- Everyone who signs in as the Console's operator shares one principal. The
  Console cannot act as several people.
- Schedules belong to a person, not to a project. Every project in the Console
  shows the same ones.
- The scheduler always refuses to sample a message from another subject, so the
  form does not offer it.
- A request can hold at most 512 KiB, which limits the size of a message.
- A change can take a moment to show. The Console waits up to five seconds for
  it, then refreshes the open page every 15 seconds.
- The Vite dev server only redirects pages to the Console, so it cannot serve
  the live screens.

## When something is wrong

If the Console does not start, read its log. The message names the setting to
fix:

```sh
docker compose -f devops/docker/compose/provider-demo/compose.yaml logs console
```

| What the Console shows | What to do |
| --- | --- |
| Sample schedules | Check that `sample-dashboard` is enabled and that `TROGONAI_SCHEDULER_NATS_URL` was set when the Console started, then reload the page. |
| `SIGNED_OUT` | Sign in to the Console again. |
| `NOT_THE_OPERATOR` | Sign in as the operator of this Console. |
| `SERVICE_UNAVAILABLE`, sign-in service | Check that the `backend` service of the demo is healthy. |
| `SERVICE_UNAVAILABLE`, scheduler could not be reached | Check that NATS and the scheduler are running, that the container can reach the URL and that the credentials file is valid. |
| `SERVICE_TIMEOUT` or `NOT_CONFIRMED` | Check that NATS is still running and that the permissions above are in place. After `NOT_CONFIRMED`, look at the list before you repeat the change, because the scheduler may have accepted it. |
| `BRIDGE_UNAVAILABLE` | Check that the Console is still running, then reload the page. |
| `SCHEDULER_TOO_OLD` | Upgrade the scheduler. |
| `PRINCIPAL_UNAUTHORIZED` | The schedule id or the subject belongs to someone else. Open the form again for a new id. |

See the [scheduler contract](../reference/scheduler.md) for how ids, ownership
and retries work.
