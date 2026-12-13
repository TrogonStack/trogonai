# Live tests

Live tests run the SDK against a real NATS broker and a real `durable-nats`
engine process. They are disabled unless `DURABLE_NATS_E2E=1` is set. The
tests obtain their broker and engine from `test/helpers/liveHarness.ts`.
The harness has two profiles: disposable and existing broker.

## Engine facts

The engine creates fixed broker resources. Their names cannot be prefixed or
scoped by a command-line option:

| Resource | Name or pattern | Definition |
| --- | --- | --- |
| Stream | `WORKFLOW` | `src/constants.rs:60`, `src/stream.rs:20-24` |
| Request subjects | `workflow.requests.*` | `src/constants.rs:61`, `src/stream.rs:17-24` |
| Timeout subjects | `workflow.timeouts.>` | `src/stream.rs:22`, `src/stream.rs:171-195` |
| KV bucket | `WORKFLOW_STATE` | `src/constants.rs:63`, `src/stream.rs:141-166` |
| KV backing stream | `KV_WORKFLOW_STATE` | Created by the NATS KV API for the bucket above |
| Durable consumers | `workflow-consumer-<partition>` | `src/stream.rs:87-112` |
| Queue group | `workflow-consumers` | `src/constants.rs:62` |

`connect-serve` accepts `--nats-url`, `--http-addr`, `--partitions`,
`--subscribe`, `--retry-ttl`, `--max-deliver`, and `--task-execution-limit`;
it has no resource-prefix or account option (`src/cmd/connect_serve.rs:14-46`).
It connects with `async_nats::connect` and has no credentials option
(`src/cmd/connect_serve.rs:50`).

Because the names are fixed, two engines in one broker account share or
overwrite the same stream, bucket, consumers, and timeout subjects. The
existing-broker profile therefore requires an account dedicated to the run.

## Disposable profile

The disposable profile is the default whenever live tests are enabled. It
needs a container runtime and a built engine binary. Build the binary first
with:

```bash
mise exec -- cargo build --locked --bin durable-nats
```

For each harness instance the profile:

- picks a loopback broker port and a loopback engine HTTP port;
- creates one broker container named `durable-ts-live-<run id>` with the
  label `durable-ts-live-run=<run id>`;
- starts one `connect-serve` process with `--partitions 1`;
- removes exactly that container and that process on normal exit, test
  failure, startup failure, termination, or when the test process is killed.

The harness writes a run record before each resource is created and again as
soon as the resource identity is known. The record names the container, the
engine pid and process group, the fixture directory, and the broker resources
created by the run. It is written through a temporary file and renamed into
place.

A watchdog process started with the run waits for the test process. It is a
detached Node.js process in its own session, started with `detached: true`
and `unref()`, so it is outside the test runner's process group and survives a
SIGKILL of that runner. Its standard output and error go to a log in the run
directory. It polls the parent pid with `kill(pid, 0)` plus a `ps` zombie
check, reads the same record, and runs the same `cleanupRecord` function and
ownership checks as normal cleanup. It exits when the record says cleanup is
complete or after it has cleaned up for a missing parent. A worker thread
would die with the test process, and a process left in the test runner's
process group would receive the same group signal.

Each run keeps its record, logs, and lock in a directory of its own. After a
finished cleanup the harness waits for the watchdog to exit and removes that
directory, and the watchdog does the same when it had to clean up. A failed
cleanup keeps the directory so the leftover names and ids can be read, and a
record placed with `DURABLE_NATS_LIVE_RECORD` is never removed. The fixture
custody directory is recorded and removed even when the test process was
killed.

The harness never lists containers by pattern for deletion and never removes a
container whose name and run label do not both match the recorded run. Engine
processes are only signalled when the recorded pid's command line contains the
recorded binary, `connect-serve`, and the recorded HTTP address.

## Existing-broker profile

Select this profile with a broker address:

```bash
DURABLE_NATS_E2E=1 \
DURABLE_NATS_LIVE_NATS_URL=nats://127.0.0.1:4222 \
DURABLE_NATS_LIVE_NATS_ANONYMOUS=1 \
mise exec -- pnpm exec vitest run test/liveSearch.test.ts
```

For a broker that needs harness credentials, use a credentials file instead:

```bash
DURABLE_NATS_E2E=1 \
DURABLE_NATS_LIVE_NATS_URL=nats://127.0.0.1:4222 \
DURABLE_NATS_LIVE_NATS_CREDS=/path/to/credentials.json \
mise exec -- pnpm exec vitest run test/liveSearch.test.ts
```

The credentials file is JSON with `user` and `password`, or with `token`. The
harness reads it by path and never prints its contents. URLs are redacted
before they are recorded or passed to the engine.

The broker account must be dedicated to the run and must allow the engine's
anonymous connection. On a broker that requires authentication, configure
`no_auth_user` to map anonymous clients to that account. The harness:

1. records every stream, consumer, and message in the account;
2. refuses to start when it finds `WORKFLOW`, `KV_WORKFLOW_STATE`,
   `workflow-consumer-*`, or the engine's subjects;
3. creates a temporary probe stream through the supplied credentials and
   requires an anonymous connection to see it, proving that the engine and
   the harness use the same account;
4. starts the engine and requires `WORKFLOW` and `KV_WORKFLOW_STATE` to appear
   in that account;
5. removes only the engine streams and consumers created by the run;
6. verifies that the recorded account state is unchanged.

If any of those checks fail, the harness stops before starting the engine or
cleans up what it started. It never removes pre-existing streams, buckets,
consumers, messages, or key-value entries.

The record stores a SHA-256 digest of the canonical account snapshot, not the
message payloads. The watchdog uses that digest to verify the final account
state after it removes the run's engine resources, so a killed run cannot be
marked clean when a foreign stream changed.

The engine has no credentials option. The live tests also connect their SDK
clients through the redacted broker URL, so a broker that requires
authentication must allow anonymous clients for both the engine and the test
clients. A credentials-only account is not a supported live-test topology.

## Environment variables

| Variable | Meaning |
| --- | --- |
| `DURABLE_NATS_E2E=1` | Enables live tests. |
| `DURABLE_NATS_LIVE_REQUIRED=1` | Turns every missing prerequisite into a failure instead of a skip. |
| `DURABLE_NATS_E2E_BINARY` | Engine binary path. Default: `target/debug/durable-nats`. |
| `DURABLE_NATS_LIVE_NATS_URL` | Existing-broker address. Selects the existing-broker profile. |
| `DURABLE_NATS_LIVE_NATS_CREDS` | Path to a JSON credentials file for the existing-broker account. |
| `DURABLE_NATS_LIVE_NATS_ANONYMOUS=1` | Allows an anonymous existing broker only when the broker itself is dedicated to the run. |
| `DURABLE_NATS_LIVE_DOCKER` | Container CLI path. Default: `docker`. |
| `DURABLE_NATS_LIVE_BROKER_IMAGE` | Disposable broker image. Default: `nats:2.14.6`. |
| `DURABLE_NATS_LIVE_RECORD` | Run-record file or directory used to inspect exact names, ids, and cleanup state. The harness keeps it after the run. |

## Required mode

With `DURABLE_NATS_LIVE_REQUIRED=1`, a missing container runtime, missing
engine binary, unreachable broker, unusable credentials, unsatisfiable
account isolation, or engine startup failure fails the test with a one-line
reason. Without it, the same conditions skip with the same reason. Required
mode does not enable live tests; `DURABLE_NATS_E2E=1` is still needed.

## Snapshot bounds

Account snapshots are bounded so a busy account cannot make the harness grow
without limit. A snapshot reads at most 500 streams, 500 consumers per stream,
10,000 messages per stream, and 20,000 messages in total. Engine-resource
reporting names at most 50 matches and reports the remainder as a count. A
snapshot that crosses one of these bounds fails isolation instead of reading
unbounded state.

## Reproduce one failing live test

```bash
DURABLE_NATS_E2E=1 mise exec -- pnpm exec vitest run test/liveSearch.test.ts
```

Add `DURABLE_NATS_LIVE_REQUIRED=1` to make a missing prerequisite fail. To
reproduce against a dedicated account on an existing broker, add
`DURABLE_NATS_LIVE_NATS_URL` and `DURABLE_NATS_LIVE_NATS_CREDS`, or
`DURABLE_NATS_LIVE_NATS_ANONYMOUS=1` when the broker is dedicated and
anonymous.

## Rules and tests

Every rule above is covered by a harness test. The live tests are gated by
`DURABLE_NATS_E2E=1`; the offline tests run in the normal suite.

| Rule | Test |
| --- | --- |
| Run ids are unique and container names and labels carry the run id | `run id uniqueness and name and label format` |
| The configured broker image is used | `broker image is passed to the fixture`, `record contents and update order` |
| The record is written before each resource and after its identity is known | `record contents and update order` |
| Required mode fails and normal mode skips with the same reason | `required mode uses the same reason for skip and fail` |
| Credentials are read by path and never rendered | `credentials are read by path and never rendered` |
| Fixed engine names, subjects, and consumers are detected | `engine resource detection covers fixed names subjects and consumers` |
| Engine-resource reporting is bounded | `engine resource reporting is bounded` |
| Snapshot stream, consumer, and message bounds are enforced | `snapshot stream and consumer bounds are enforced`, `snapshot message bounds are enforced`, `snapshot message range rejects an inverted sequence` |
| State verification names changes without dumping values | `snapshot diff names changes without values` |
| Cleanup runs once per harness | `cleanup runs once per harness` |
| The watchdog starts once and is reaped before the run directory goes | `watchdog starts only once`, `clean close waits for the watchdog before removing the directory`, `clean close kills a watchdog that does not exit`, `clean close reaps a real watchdog and leaves no directory` |
| A finished cleanup removes the run directory the harness created | `a finished cleanup removes the run directory it created`, `watchdog removes a run directory the run created` |
| A failed cleanup keeps the run directory and the watchdog | `a failed cleanup keeps the run directory`, `failed cleanup keeps the watchdog`, `watchdog keeps the run directory when cleanup fails` |
| A configured record is kept | `a configured record is kept after a finished cleanup`, `watchdog keeps a configured record` |
| The watchdog waits for the parent and exits on an already clean record | `watchdog waits for parent exit before cleanup`, `watchdog exits when cleanup already complete` |
| Engine process ownership needs binary, `connect-serve`, and HTTP address | `process ownership requires binary and marker`, `stop engine leaves foreign process`, `stop engine does not signal without full identity`, `watchdog cleanup leaves a foreign process` |
| Engine termination escalates to SIGKILL when SIGTERM is ignored | `engine exits on a plain terminate signal`, `engine is escalated when it ignores terminate` |
| Container ownership needs exact name and run label | `container ownership requires exact name and run label`, `remove owned container leaves a foreign container`, `watchdog cleanup leaves a foreign container` |
| Normal, watchdog, and stop/start paths enforce ownership | `close leaves foreign container`, `stop broker and start broker require ownership` |
| Disposable runs remove their own container and engine | `disposable run cleans its own resources` |
| Parallel disposable runs are isolated | `two disposable runs are isolated in parallel` |
| A failed test process leaves no container or engine | `a deliberately failing test cleans up` |
| A killed test process is cleaned by the watchdog | `a killed test process is cleaned by the watchdog` |
| An engine startup failure leaves no broker | `engine startup failure cleans the disposable broker` |
| Existing-broker cleanup removes only run-created engine resources | `cleanup existing removes created engine consumers`, `cleanup existing record removes only created engine resources`, `existing broker profile preserves a foreign stream` |
| Existing-broker cleanup verifies the final account state | `cleanup existing record verifies unchanged account state`, `watchdog cleanup detects an existing account state change` |
| Existing-broker cleanup leaves earlier and foreign resources | `cleanup existing leaves earlier and foreign resources` |
| Pre-existing engine resources are refused before engine start | `pre-existing engine resources are refused before engine start`, `existing broker profile refuses pre-existing engine resources` |
| Missing engine binary fails or skips with its reason | `missing engine binary fails or skips with its reason` |
| Missing container runtime fails or skips with its reason | `missing container runtime fails or skips with its reason` |
| Unreachable broker fails or skips with its reason | `unreachable broker fails or skips with its reason` |
| Missing existing-broker isolation configuration fails or skips | `missing existing-broker isolation configuration fails or skips` |

## What is not proven

- The authenticated existing-broker path is implemented with the same
  `no_auth_user` account probe as the Python harness, but the live tests use a
  dedicated anonymous broker. A real multi-account broker with
  `no_auth_user` mapping is not exercised.
- Only macOS and Linux process semantics are covered. Windows process groups
  and signals are not exercised.
- The disposable profile uses one local broker. Clustered JetStream, remote
  accounts, and multiple engines in one account are not exercised.
- The watchdog depends on the run record. Cleanup after host power loss, a
  corrupted record, or a deleted record directory is not claimed.
- The worker readiness restart case is only meaningful in the disposable
  profile because an existing broker is not owned by the run. That test skips
  the restart assertion in the existing-broker profile.
- The live tests do not prove that a credentials-only broker works. The
  engine has no credentials option, and the test clients use the redacted
  broker URL.

## Differences from the Python harness

- The TypeScript harness runs under Vitest and is asynchronous; the Python
  harness uses pytest fixtures. Both use the same environment variable names
  and the same ownership rules.
- The watchdog is a detached Node.js process running the same TypeScript
  module through native type stripping. The Python watchdog is a detached
  Python process. Both are outside the test runner's process group.
- The disposable broker uses the existing `NatsFixture` custody protocol:
  `docker create` with a cidfile and owner id, then `docker start`. The Python
  harness uses `docker run --detach`.
- The TypeScript record uses `created_at_ms` because a JavaScript number cannot
  safely represent nanoseconds. The Python record uses `created_at_ns`.
- TypeScript live tests keep one engine per file where the existing tests
  already shared setup, and use a per-test engine where the existing tests
  started one per test. The Python fixture defaults to one engine per test.
- There is no TypeScript legacy broker variable equivalent to
  `DURABLE_PYTHON_E2E_NATS_URL`. `DURABLE_WORKER_RECOVERY_NATS_URL` is mapped
  to the standard existing-broker variables for the worker recovery test.
- The TypeScript snapshot adds explicit stream, consumer, and total-message
  bounds. The Python harness bounds messages per stream.
- The TypeScript record stores a canonical snapshot digest so the watchdog can
  verify the final account state without writing message payloads into the
  record. The Python watchdog deletes from the recorded resource names
  without a final digest comparison.
- A test that started both `serve` and `connect-serve` now starts only
  `connect-serve`; that subcommand runs both the NATS transport and the HTTP
  gateway. A test that started only `serve` also uses `connect-serve`, which is
  a superset of the NATS transport. The assertions are unchanged.
