# Live tests

Live tests run the Rust SDK against a real NATS broker with JetStream and a
real `durable-nats` engine. They are marked `#[ignore]`, so they do not run in
the normal suite. Run them with `cargo test -- --ignored`. There is no
`DURABLE_NATS_E2E` gate in the Rust SDK.

All live tests obtain their broker and engine from
`tests/support/live_harness.rs`. The harness has a disposable profile, an
existing-broker profile, and a broker-only mode for worker tests that do not
need an engine. The live resource-bounds workload is documented in
[resource bounds](resource-bounds.md).

## Engine facts

The engine creates fixed broker resources. Their names cannot be prefixed or
scoped by a command-line option:

| Resource | Name or pattern | Definition |
| --- | --- | --- |
| Stream | `WORKFLOW` | `src/constants.rs:60`, `src/stream.rs:7-24` |
| Request subjects | `workflow.requests.*` | `src/constants.rs:61` |
| Timeout subjects | `workflow.timeouts.>` | `src/stream.rs:22` |
| KV bucket | `WORKFLOW_STATE` | `src/constants.rs:63`, `src/stream.rs:142-166` |
| KV backing stream | `KV_WORKFLOW_STATE` | Created by the NATS KV API |
| Durable consumers | `workflow-consumer-<partition>` | `src/stream.rs:87-112` |
| Queue group | `workflow-consumers` | `src/constants.rs:62` |

`connect-serve` accepts `--nats-url`, `--http-addr`, `--partitions`,
`--subscribe`, `--retry-ttl`, `--max-deliver`, and `--task-execution-limit`.
It connects with `async_nats::connect` and has no credentials option
(`src/cmd/connect_serve.rs:14-46`, `src/cmd/connect_serve.rs:50`).

Because the names are fixed, two engines in one broker account share or
overwrite the same stream, bucket, consumers, and timeout subjects. The
existing-broker profile therefore requires an account dedicated to the run.

## Disposable profile

The disposable profile is the default. It needs a container runtime and a
built engine binary. Build the binary from the repository root with:

```bash
mise exec -- cargo build --locked --bin durable-nats
```

The binary path is `DURABLE_NATS_E2E_BINARY` when set, otherwise the workspace
`target/debug/durable-nats`. The harness checks that the path is a file with an
execute bit before it starts Docker, connects to a broker, starts a watchdog,
or starts an engine.

For each harness instance the profile:

- creates a run id from the current time, process id, and random value;
- creates a run directory under the system temporary directory;
- writes the run record before each resource is created and again when its
  identity is known;
- starts a detached watchdog before the broker container;
- creates one broker container named `durable-rust-live-<run id>` with the
  label `durable-rust-live-run=<run id>`;
- asks Docker to allocate the host broker port, avoiding a reserve-then-release
  port race between parallel test binaries;
- starts one `connect-serve` process with `--partitions 1` in its own process
  group;
- records the engine-created streams and consumers once they are visible;
- removes exactly that container and that process group on normal exit, test
  failure, setup failure, termination, or when the test process is killed.

The harness drives the `docker` CLI directly instead of using
`testcontainers`. The deciding requirements are an explicit ownership record
before creation, cleanup after SIGKILL through a separate process, and bounded
command output. Every CLI call has a timeout and captures at most 64 KiB per
stream while continuing to drain the pipe.

## Existing-broker profile

Select this profile with a broker address:

```bash
DURABLE_NATS_LIVE_NATS_URL=nats://127.0.0.1:4222 \
DURABLE_NATS_LIVE_NATS_ANONYMOUS=1 \
DURABLE_NATS_E2E_BINARY=/path/to/durable-nats \
mise exec -- cargo test --locked --test live_search_test -- --ignored
```

For a broker that needs harness credentials, use a credentials file:

```bash
DURABLE_NATS_LIVE_NATS_URL=nats://127.0.0.1:4222 \
DURABLE_NATS_LIVE_NATS_CREDS=/path/to/credentials.json \
DURABLE_NATS_E2E_BINARY=/path/to/durable-nats \
mise exec -- cargo test --locked --test live_search_test -- --ignored
```

The credentials file is JSON with `user` and `password`, or with `token`.
The harness reads it by path and never records or renders its contents. URL
userinfo is also accepted and is stripped from the URL before it is recorded,
logged, or passed to the engine.

The broker account must be dedicated to the run and must allow the engine's
anonymous connection. On a broker that requires authentication, configure
`no_auth_user` to map anonymous clients to that account. A credentials-only
account is not a supported topology because the engine and the SDK clients
must use the same anonymous account.

The harness:

1. snapshots streams, consumers, stream state, and bounded message contents
   through the supplied credentials;
2. refuses to start when it finds `WORKFLOW`, `KV_WORKFLOW_STATE`,
   `workflow-consumer-*`, or the engine's subjects;
3. when credentials are supplied, creates a temporary probe stream and
   requires an anonymous connection to see it, proving that the engine and
   the harness use the same account;
4. writes the snapshot digest and resource names to the run record, starts
   the watchdog, and starts the engine;
5. requires `WORKFLOW` and `KV_WORKFLOW_STATE` to appear in that account;
6. removes only fixed engine streams that were absent from the initial
   snapshot, the consumers on those streams, and the recorded account probe;
7. compares the final snapshot digest with the initial digest.

If any check fails, the harness stops before starting the engine or cleans up
what it started. It never removes pre-existing streams, consumers, messages,
or key-value entries.

The record stores a SHA-256 digest of the canonical account snapshot, not the
message payloads. The watchdog uses the digest to verify the final account
state after it removes the run's engine resources, so a killed run cannot be
marked clean when a foreign stream changed.

## Broker-only mode

Some worker lifecycle tests need a NATS broker but no engine. They use the
same harness with `HarnessOptions::broker_only()`. In the disposable profile
this starts and owns only the broker. In the existing-broker profile it
verifies reachability and leaves all account state untouched.

## Run record and ownership

The record lists the run id, profile, parent pid, container name and id,
engine pid and process group, HTTP address, binary path, redacted broker URL,
created resources, snapshot digest, cleanup attempts, and cleanup state. It is
written through a temporary file and renamed into place with mode `0600`.

Ownership checks apply to every stop or delete:

| Resource | Required identity |
| --- | --- |
| Broker container | Exact recorded name, `durable-rust-live-run=<run id>` label, and recorded container id when known |
| Engine process | Live pid whose command contains the recorded binary, `connect-serve`, and the recorded HTTP address |
| Existing-broker resources | Fixed engine streams absent from the initial snapshot, consumers on those streams, and the account probe named in the record |
| Account probe | The exact probe stream name in the run record |

The harness never lists containers by pattern for deletion. It inspects the
recorded name and only acts when both the name and label match.

## Cleanup and the watchdog

Normal cleanup is synchronous and idempotent. The watchdog is a separate test
process started with the same test binary, filtered to the internal
`support::live_watchdog_entry` test. It runs in a new process group, outside
the test runner's group, so a group signal to the test process does not kill
the watchdog. A thread would die with the test process and cannot satisfy the
SIGKILL case.

The watchdog polls the parent pid with `kill(pid, 0)` and a `ps` state check.
A zombie parent counts as gone. Once the parent is gone, the watchdog reads
the record, takes the same file lock as normal cleanup, runs the same
ownership checks and cleanup code, records the outcome, and exits. It exits
without cleaning while the parent is alive or when the record already says
cleanup is complete.

Engine termination sends SIGTERM to the recorded process group, waits two
seconds, sends SIGKILL, waits one more second, and confirms that the pid is
gone. The engine and any children share that group because the harness starts
the engine with a new process group.

Each run keeps its record, lock, and logs in one directory. After a successful
cleanup the harness waits for the watchdog, kills it if it does not exit within
five seconds, and removes a run directory that this run created. The watchdog
does the same after its own successful cleanup. A failed cleanup keeps the
directory for diagnosis, and the harness leaves its watchdog running for a
retry. A watchdog that fails its own cleanup records the failure and exits.
A record path configured with `DURABLE_NATS_LIVE_RECORD` is never removed.

## Snapshot bounds

Snapshots are bounded so a busy account cannot make the harness grow without
limit:

| Item | Bound |
| --- | --- |
| Streams | 500 |
| Consumers per stream | 500 |
| Messages per stream | 10,000 |
| Messages per account snapshot | 20,000 |
| Reported engine-resource matches | 50 plus an omitted count |
| Broker response payload | 8 MiB |
| Captured stdout or stderr per command | 64 KiB |

Stream and consumer listing continues until an empty page even when the
broker's `total` field is smaller than the returned batch. The harness enforces
the bounds on the names it actually received, so an understated total cannot
bypass them.

## Environment variables

| Variable | Meaning |
| --- | --- |
| `DURABLE_NATS_LIVE_REQUIRED=1` | Turns every missing prerequisite into a failure instead of a skip. |
| `DURABLE_NATS_E2E_BINARY` | Engine binary path. Default: workspace `target/debug/durable-nats`. |
| `DURABLE_NATS_LIVE_NATS_URL` | Existing-broker address. Selects the existing-broker profile. |
| `DURABLE_NATS_LIVE_NATS_CREDS` | Path to a JSON credentials file for the existing-broker account. |
| `DURABLE_NATS_LIVE_NATS_ANONYMOUS=1` | Allows an anonymous existing broker only when the broker itself is dedicated to the run. |
| `DURABLE_NATS_LIVE_DOCKER` | Container CLI path. Default: `docker`. |
| `DURABLE_NATS_LIVE_BROKER_IMAGE` | Disposable broker image. Default: `nats:2.14.6`. |
| `DURABLE_NATS_LIVE_RECORD` | Run-record file or existing directory used to inspect exact names, ids, and cleanup state. The harness keeps it after the run. |

The legacy `DURABLE_RUST_SDK_NATS_URL` and `DURABLE_NATS_BIN` names are not
used. Tests use the standard names above.

## Required mode

With `DURABLE_NATS_LIVE_REQUIRED=1`, a missing container runtime, missing or
non-executable engine binary, unreachable broker, unusable credentials,
unsatisfiable account isolation, pre-existing engine resources, or engine
startup failure fails the test with a one-line reason. Without it, the same
condition prints `SKIP: <reason>` and returns early. Rust has no runtime skip
result, so every live test uses `let Some(live) = ... else { return; }`.

Required mode does not enable the ignored tests; `-- --ignored` is still
needed.

## Reproduce one failing live test

```bash
DURABLE_NATS_E2E_BINARY=/path/to/durable-nats \
mise exec -- cargo test --locked --test live_search_test -- --ignored
```

Add `DURABLE_NATS_LIVE_REQUIRED=1` to make a missing prerequisite fail. To
reproduce against a dedicated account on an existing broker, add
`DURABLE_NATS_LIVE_NATS_URL` and either `DURABLE_NATS_LIVE_NATS_CREDS` or
`DURABLE_NATS_LIVE_NATS_ANONYMOUS=1`.

To run the harness tests without Docker or an engine:

```bash
mise exec -- cargo test --locked --test live_harness_test
```

To run the harness's live tests, set `DURABLE_NATS_E2E_BINARY` and add
`-- --ignored`.

## Rules and tests

The harness tests live in `tests/live_harness_test.rs`. Tests that need a real
broker or engine are marked `#[ignore]`; the rest run in the normal suite.

| Rule | Test |
| --- | --- |
| Run ids are unique and names and labels carry the run id | `run_id_uniqueness_and_name_and_label_format` |
| The record is complete, atomic, and written before resource creation | `record_contents_are_written_atomically_and_read_back`, `record_contents_and_update_order_are_pinned` |
| Docker CLI and broker image overrides are used | `configured_docker_cli_and_broker_image_are_used` |
| Required mode fails and normal mode skips with the same reason | `required_mode_uses_the_same_reason_for_skip_and_fail`, `missing_engine_binary_in_the_existing_profile_fails_or_skips` |
| Missing or non-executable engine binaries are rejected before startup | `missing_and_non_executable_engine_binary_are_distinguished`, `missing_engine_binary_in_the_existing_profile_fails_or_skips` |
| Missing container runtime fails or skips with its reason | `missing_container_runtime_fails_or_skips_with_its_reason`, `empty_docker_info_is_unavailable` |
| Unreachable broker fails or skips with its reason | `unreachable_broker_fails_or_skips_with_its_reason` |
| Missing existing-broker isolation configuration fails or skips | `missing_existing_broker_isolation_configuration_fails_or_skips` |
| Credentials are read by path and never rendered | `credentials_are_read_by_path_and_never_rendered` |
| Fixed engine names, subjects, and consumers are detected | `engine_resource_detection_covers_fixed_names_subjects_and_consumers` |
| Engine-resource reporting is bounded | `engine_resource_reporting_is_bounded` |
| Stream and consumer bounds hold when the broker understates totals | `snapshot_stream_and_consumer_bounds_hold_when_totals_are_understated`, `consumer_listing_follows_an_understated_total`, `snapshot_stream_and_consumer_total_bounds_are_enforced` |
| Message bounds and inverted ranges are enforced | `snapshot_message_bounds_are_enforced`, `snapshot_total_message_bound_is_enforced`, `snapshot_message_range_rejects_an_inverted_sequence`, `snapshot_rejects_a_message_count_above_its_sequence_range`, `snapshot_reads_messages_when_the_broker_understates_count` |
| Snapshot comparison names changes without values | `snapshot_diff_names_changes_without_values` |
| Container ownership needs exact name and run label | `container_ownership_requires_exact_name_and_run_label`, `container_ownership_rejects_a_mismatched_inspected_name`, `remove_owned_container_leaves_a_foreign_container` |
| Broker stop and start need ownership | `stop_and_start_broker_require_ownership` |
| Engine ownership needs binary, `connect-serve`, and HTTP address | `process_ownership_requires_binary_and_marker` |
| Engine termination escalates when SIGTERM is ignored | `engine_termination_stops_after_plain_terminate`, `engine_termination_escalates_when_terminate_is_ignored`, `engine_termination_fails_when_the_process_survives_sigkill` |
| Command output and duration are bounded | `command_output_is_bounded_and_timeouts_are_reported` |
| Broker response payloads are bounded | `broker_response_bound_is_enforced` |
| A finished cleanup removes a run-created directory | `finished_cleanup_removes_the_run_directory_it_created` |
| A failed cleanup keeps the run directory and the watchdog | `failed_cleanup_keeps_the_run_directory`, `failed_cleanup_keeps_the_watchdog_child` |
| A configured record is kept | `record_contents_and_update_order_are_pinned`, `watchdog_cleans_when_the_parent_is_gone_and_keeps_a_configured_record` |
| The watchdog is reaped before the run directory is removed | `clean_close_kills_a_watchdog_that_does_not_exit` |
| The watchdog waits for parent exit before cleanup | `watchdog_waits_for_parent_exit_before_cleanup` |
| The watchdog exits on an already clean record | `watchdog_exits_when_parent_is_alive_and_cleanup_is_complete` |
| The watchdog cleans after the parent is gone | `watchdog_cleans_when_the_parent_is_gone_and_keeps_a_configured_record` |
| A zombie parent counts as gone | `a_zombie_parent_counts_as_gone` |
| The watchdog removes a run-created directory | `watchdog_removes_a_run_directory_the_run_created` |
| The watchdog keeps the directory when cleanup fails | `watchdog_keeps_the_run_directory_when_cleanup_fails` |
| Watchdog cleanup leaves a foreign container | `watchdog_cleanup_leaves_a_foreign_container` |
| Watchdog cleanup leaves a foreign engine process | `watchdog_cleanup_leaves_a_foreign_engine_process` |
| Existing cleanup removes only run-created engine resources | `existing_cleanup_removes_only_engine_resources_and_preserves_state`, `existing_cleanup_skips_a_broker_only_record_even_with_a_snapshot`, `existing_cleanup_leaves_a_preexisting_engine_stream` |
| Existing cleanup detects account state changes | `existing_cleanup_detects_an_account_state_change` |
| Watchdog existing cleanup detects account state changes | `watchdog_existing_cleanup_detects_an_account_state_change` |
| Probe cleanup tolerates an absent probe and removes a recorded probe | `probe_cleanup_tolerates_a_missing_probe`, `probe_cleanup_removes_the_recorded_probe` |
| Pre-existing engine resources are refused before engine start | `pre_existing_engine_resources_are_refused_before_engine_start` |
| Broker-only existing mode leaves the account untouched | `broker_only_existing_close_does_not_touch_the_account` |
| Disposable runs remove their own container and engine | `disposable_run_cleans_its_own_resources` |
| Parallel disposable runs are isolated | `two_disposable_runs_are_isolated_in_parallel` |
| A deliberately panicking test leaves no resources | `a_deliberately_failing_test_cleans_up` |
| A killed test process is cleaned by the watchdog | `a_killed_test_process_is_cleaned_by_the_watchdog` |
| An engine startup failure removes the disposable broker | `engine_startup_failure_cleans_the_disposable_broker` |
| Existing-broker cleanup preserves a foreign stream | `existing_broker_profile_preserves_a_foreign_stream` |

## What is not proven

- The authenticated existing-broker path uses the same `no_auth_user` account
  probe as the sibling harnesses, but the live tests use a dedicated anonymous
  broker. A real multi-account broker with `no_auth_user` mapping is not
  exercised.
- Only macOS and Linux process semantics are covered. Windows process groups
  and signals are not exercised.
- The disposable profile uses one local broker. Clustered JetStream, remote
  accounts, and multiple engines in one account are not exercised.
- The watchdog depends on the run record. Cleanup after host power loss, a
  corrupted record, or a deleted record directory is not claimed.
- The live tests do not prove that a credentials-only broker works. The engine
  has no credentials option, and the test clients use the redacted broker URL.
- The worker readiness restart case needs the disposable profile because an
  existing broker is not owned by the run.
- `docker_schedule_creates_promise_on_tick` also fails with the original
  pre-harness setup in this checkout: the schedule creates its promises, but
  the workers do not settle them within the test's eight-second window. That
  baseline failure is not caused by the harness.

## Differences from the Python and TypeScript harnesses

- Rust has no runtime skip result. `LiveHarness::start` returns no harness
  after printing a skip reason, and the test returns early. TypeScript uses
  `skip()` and Python uses pytest's skip exception.
- The watchdog is a hidden ignored test in each live test binary. Python uses
  a Python process and TypeScript uses a Node.js process. All three are
  separate operating system processes in their own session or process group.
- The Rust harness uses the Docker CLI directly. TypeScript uses its
  `NatsFixture` custody protocol and Python uses `docker run --detach`.
- Rust adds `broker_only()` for tests that need a broker but no engine.
- The Rust record uses `created_at_ms`, matching the TypeScript harness.
- The Rust snapshot stores a canonical digest, matching the TypeScript
  harness. It does not write message payloads into the run record.
