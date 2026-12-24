# Live tests

Live tests run the SDK against a real NATS broker and a real `durable-nats`
engine process. They are selected with the `e2e` ExUnit tag:

```bash
mise exec -- mix test --include e2e
```

The live resource-bounds workload is documented in
[resource bounds](resource-bounds.md).

Build the engine first from the repository root:

```bash
mise exec -- cargo build --locked --bin durable-nats
```

Python uses `DURABLE_NATS_E2E=1` to select its live tests. Elixir uses
`--include e2e` for that job, so `DURABLE_NATS_E2E` does not select or enable
anything here. `DURABLE_NATS_LIVE_REQUIRED=1` changes a missing prerequisite
from a skip into a failure; it does not select the tests.

All live tests obtain their broker and engine from
`DurableNats.LiveHarness`. There are two profiles: disposable and existing
broker.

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

The disposable profile is the default. It needs a container runtime and a
built engine binary. For each run the harness:

- picks a loopback broker port and a loopback engine HTTP port;
- creates one broker volume and one broker container whose names carry the
  run id, with the label `durable-elixir-live-run=<run id>`;
- starts one `connect-serve` process with `--partitions 1`;
- removes exactly that container, volume, and process on normal exit, test
  failure, startup failure, or when the test VM is killed.

A watchdog process started with the run waits for the test VM. If the VM
disappears, the watchdog reads the run record and performs the same cleanup.
It uses the same ownership checks as normal cleanup.

Each run keeps its record and logs in a directory of its own. After a
finished cleanup the harness waits for the watchdog to exit and removes that
directory, and the watchdog does the same when it had to clean up. A failed
cleanup keeps the directory so the leftover names and ids can be read, and a
record placed with `DURABLE_NATS_LIVE_RECORD` is never removed.

The harness never lists containers by pattern and never removes a container
whose name and run label do not both match the recorded run.

## Existing-broker profile

Select this profile with a broker address:

```bash
DURABLE_NATS_LIVE_NATS_URL=nats://127.0.0.1:4222 \
DURABLE_NATS_LIVE_NATS_ANONYMOUS=1 \
mise exec -- mix test --include e2e test/e2e/live_search_e2e_test.exs
```

For an authenticated account, supply a JSON credentials file and allow the
engine's anonymous connection to reach the same account:

```bash
DURABLE_NATS_LIVE_NATS_URL=nats://127.0.0.1:4222 \
DURABLE_NATS_LIVE_NATS_CREDS=/path/to/credentials.json \
mise exec -- mix test --include e2e test/e2e/live_search_e2e_test.exs
```

The credentials file is JSON with `user` and `password`, or with `token`.
The harness reads it by path and never prints its contents. Because the
engine has no credentials option, a broker that requires authentication must
map anonymous clients to the dedicated account with `no_auth_user`. The
harness creates a temporary probe stream through the supplied credentials and
requires an anonymous connection to see it, proving both connections use the
same account.

The broker account must be dedicated to the run. The harness:

1. records every stream, consumer, and message in the account, with a
   bound of 64 streams, 256 consumers, and 10,000 message slots;
2. refuses to start when it finds `WORKFLOW`, `KV_WORKFLOW_STATE`,
   `workflow-consumer-*`, or the engine's subjects;
3. creates and removes the account probe when credentials are supplied;
4. starts the engine and requires `WORKFLOW` and `KV_WORKFLOW_STATE` to appear
   in that account;
5. removes only the recorded engine streams and consumers created by the run;
6. verifies that the recorded account state is unchanged.

If any of those checks fail, the harness stops before starting the engine or
cleans up what it started. It never removes pre-existing streams, buckets,
consumers, messages, or key-value entries.

## Environment variables

| Variable | Meaning |
| --- | --- |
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
mode does not select live tests; `--include e2e` is still needed.

## Reproduce one failing live test

```bash
mise exec -- mix test --include e2e test/e2e/live_search_e2e_test.exs
```

Add `DURABLE_NATS_LIVE_REQUIRED=1` to make a missing prerequisite fail. To
reproduce against a dedicated account on an existing broker, add
`DURABLE_NATS_LIVE_NATS_URL` and `DURABLE_NATS_LIVE_NATS_CREDS`, or
`DURABLE_NATS_LIVE_NATS_ANONYMOUS=1` for a dedicated anonymous broker.

## Rules and tests

Every rule above is covered by a harness test. The offline tests run in the
normal suite. The live harness tests are tagged `e2e` and run with the rest of
the live suite.

| Rule | Test |
| --- | --- |
| `--include e2e`, not `DURABLE_NATS_E2E`, selects live tests | `e2e environment variable does not enable live tests` |
| Required mode fails and normal mode skips with the same reason | `required mode uses the same reason for skip and fail` |
| Startup skip reasons follow the selected profile and required mode | `startup skip reason follows required mode and profile` |
| Credentials are read by path and never rendered | `credentials are read by path and never rendered` |
| Credential files support user/password and token shapes | `token credentials and invalid credential files are handled`, `connect options keep credentials out of the command line` |
| Fixed engine names, subjects, and consumers are detected | `engine resource detection covers fixed streams subjects and consumers` |
| Pre-existing engine resources are refused before engine start | `existing broker preflight refuses engine resources and missing isolation` |
| State verification names changes without dumping values | `snapshot diff names changed streams without values` |
| Snapshot collections have bounded size | `snapshot collections are bounded` |
| Request failures and idempotent not-found handling are explicit | `request failures require an error without success`, `not-found errors are recognized for idempotent cleanup` |
| Cleanup runs once per harness | `a configured record is kept after successful cleanup` |
| A finished cleanup removes the run directory the harness created | `watchdog removes a run directory it owns after cleanup` |
| A failed cleanup keeps the run directory | `watchdog keeps the run directory when cleanup fails` |
| A volume removal failure keeps the run directory | `cleanup fails when an owned volume cannot be removed` |
| A configured record is kept | `a configured record is kept after successful cleanup`, `watchdog keeps a configured record after cleanup` |
| A configured record file keeps its parent directory | `a configured record file keeps its parent directory` |
| The watchdog is reaped before the run directory goes | `a killed child is reaped by the watchdog`, `two disposable runs are isolated` |
| A watchdog that belongs to another run is never signalled or treated as owned | `a watchdog from another run is not reaped as this run's watchdog` |
| The watchdog waits while the parent is alive and exits on a clean record | `watchdog waits while parent is alive`, `watchdog exits without cleanup when record is already clean` |
| The watchdog starts once per run | `the watchdog starts only once` |
| Unexpected watchdog cleanup results are recorded | `watchdog records unexpected cleanup results and exceptions` |
| Engine process ownership needs binary and run-specific marker | `process ownership needs binary and connect-serve marker`, `engine termination does not signal a foreign process` |
| Zombie and invalid process ids are not live | `process liveness rejects zombies and invalid pids` |
| Container and volume ownership need exact name and run label | `container ownership requires both name and label`, `volume ownership requires both name and label` |
| Record identity is written before each create | `record identity is written before each docker create` |
| Engine termination sends TERM then escalates to KILL | `engine termination sends TERM then escalates to KILL`, `engine termination stops after TERM when the process exits`, `engine termination fails when the process will not die` |
| Run ids are unique and names carry the run id | `run ids are unique and names carry the run id` |
| Disposable runs clean their own resources | `two disposable runs are isolated` |
| Parallel runs do not collide | `two disposable runs are isolated` |
| Engine startup failure still cleans the broker and engine | `an engine startup failure cleans up` |
| A failed test process leaves no container, engine, or broker resources | `a failed child cleans up` |
| A killed test VM is cleaned by the watchdog | `a killed child is reaped by the watchdog` |
| Existing-broker state is unchanged after the run | `an existing broker keeps a foreign stream untouched` |
| External changes to recorded state fail the run | `an existing broker detects state changes` |
| An existing-broker run that never started the engine does not claim engine resources | `an existing broker does not claim engine resources when the engine never started` |
| Cleanup from a record discovers resources only with an engine pid and record path | `cleanup from a record discovers resources only with an engine pid and record path` |
| Existing-broker runs remove only engine resources they created | `broker deletion ownership checks require engine names and prior absence`, `created resources excludes foreign streams and consumers`, `an existing broker keeps a foreign stream untouched` |

## Differences from the Python harness

- Python selects live tests with `DURABLE_NATS_E2E=1`; this SDK uses
  `mix test --include e2e`.
- The disposable broker uses a named volume so the existing restart tests can
  stop and start the same broker without losing JetStream state.
- The watchdog is a separate BEAM OS process, started through the `elixir`
  executable. It is not a process inside the test VM.
- The run record stores a digest of the broker snapshot, not message payloads.
  Normal cleanup compares the in-memory snapshot; watchdog cleanup compares
  the digest.
- This SDK has no Python legacy broker variable.
- The broker client used by the harness accepts `nats://` URLs. TLS and
  credential-bearing URLs for the engine are not supported because the engine
  has no credentials option.

## What is not proven

- The authenticated `no_auth_user` path is implemented but is not exercised
  against a live authenticated broker. The live existing-broker test uses a
  dedicated anonymous broker.
- The watchdog is verified on macOS. The process and signal commands are
  chosen for macOS and Linux, but Linux is not exercised here.
- The SIGKILL test kills the VM after setup completes. A kill during the
  small window between creating a resource and recording its identity is not
  exercised.
- Snapshot bounds are unit-tested, but a live account at those bounds is not
  created.
- Remote Docker, rootless Docker, TLS broker URLs, and broker URLs with
  userinfo are not exercised.
