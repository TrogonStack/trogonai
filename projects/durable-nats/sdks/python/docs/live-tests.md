# Live tests

Live tests run the SDK against a real NATS broker and a real `durable-nats`
engine process. They are disabled unless `DURABLE_NATS_E2E=1` is set. Use
`-rs` in pytest arguments when you want skip reasons printed.

All live tests obtain their broker and engine from
`tests/live_harness.py`. The harness has two profiles: disposable and existing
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

The disposable profile is the default whenever live tests are enabled. It
needs a container runtime and a built engine binary. Build the binary first
with:

```bash
mise exec -- cargo build --locked --bin durable-nats
```

For each harness instance the profile:

- picks a loopback broker port and a loopback engine HTTP port;
- creates one broker container named `durable-python-live-<run id>` with the
  label `durable-python-live-run=<run id>`;
- starts one `connect-serve` process with `--partitions 1`;
- removes exactly that container and that process on normal exit, test
  failure, startup failure, termination, or when the test process is killed.

A watchdog process started with the run waits for the test process. If the
test process disappears, the watchdog removes the recorded container and
engine process. It uses the same ownership checks as normal cleanup.

Each run keeps its record, logs, and lock in a directory of its own. After a
finished cleanup the harness waits for the watchdog to exit and removes that
directory, and the watchdog does the same when it had to clean up. A failed
cleanup keeps the directory so the leftover names and ids can be read, and a
record placed with `DURABLE_NATS_LIVE_RECORD` is never removed.

The harness never lists containers by pattern and never removes a container
whose name and run label do not both match the recorded run.

## Existing-broker profile

Select this profile with a broker address:

```bash
DURABLE_NATS_E2E=1 \
DURABLE_NATS_LIVE_NATS_URL=nats://127.0.0.1:4222 \
DURABLE_NATS_LIVE_NATS_CREDS=/path/to/credentials.json \
mise exec -- uv run --frozen --extra dev python -m pytest \
  tests/test_live_search.py
```

The credentials file is JSON with `user` and `password`, or with `token`.
The harness reads it by path and never prints its contents. The legacy
`DURABLE_PYTHON_E2E_NATS_URL` variable is also accepted for loopback brokers
and implies an anonymous engine.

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

## Environment variables

| Variable | Meaning |
| --- | --- |
| `DURABLE_NATS_E2E=1` | Enables live tests. |
| `DURABLE_NATS_LIVE_REQUIRED=1` | Turns every missing prerequisite into a failure instead of a skip. |
| `DURABLE_NATS_E2E_BINARY` | Engine binary path. Default: `target/debug/durable-nats`. |
| `DURABLE_NATS_LIVE_NATS_URL` | Existing-broker address. Selects the existing-broker profile. |
| `DURABLE_PYTHON_E2E_NATS_URL` | Legacy loopback-only existing-broker address. |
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

## Reproduce one failing live test

```bash
DURABLE_NATS_E2E=1 mise exec -- uv run --frozen --extra dev python -m pytest \
  -q -p no:cacheprovider tests/test_live_search.py::test_search_filters_pages_and_replays_pending
```

Add `DURABLE_NATS_LIVE_REQUIRED=1` to make a missing prerequisite fail. To
reproduce against a dedicated account on an existing broker, add
`DURABLE_NATS_LIVE_NATS_URL` and `DURABLE_NATS_LIVE_NATS_CREDS`.

## Rules and tests

Every rule above is covered by a harness test. The live tests are gated by
`DURABLE_NATS_E2E=1`; the offline tests run in the normal suite.

| Rule | Test |
| --- | --- |
| Required mode fails and normal mode skips with the same reason | `test_required_mode_uses_the_same_reason_for_skip_and_fail` |
| Credentials are read by path and never rendered | `test_credentials_are_read_by_path_and_never_rendered` |
| Fixed engine names, subjects, and consumers are detected | `test_engine_resource_detection_covers_fixed_names_subjects_and_consumers` |
| State verification names changes without dumping values | `test_snapshot_diff_names_changes_without_values` |
| Cleanup runs once per harness | `test_close_runs_cleanup_only_once`, `test_watchdog_starts_only_once`, `test_watchdog_exits_when_cleanup_already_complete` |
| A finished cleanup removes the run directory the harness created | `test_clean_close_removes_the_run_directory_it_created`, `test_close_removes_its_run_directory_when_record_is_already_clean`, `test_watchdog_removes_a_run_directory_the_run_created` |
| A failed cleanup keeps the run directory and the watchdog | `test_failed_cleanup_keeps_the_run_directory_and_the_watchdog`, `test_watchdog_keeps_the_run_directory_when_cleanup_fails` |
| A configured record is kept | `test_clean_close_keeps_a_configured_record`, `test_watchdog_keeps_a_configured_record` |
| The watchdog is reaped before the run directory goes | `test_clean_close_waits_for_the_watchdog_before_removing_the_directory`, `test_clean_close_kills_a_watchdog_that_does_not_exit`, `test_clean_close_reaps_a_real_watchdog_and_leaves_no_directory` |
| Engine process ownership needs binary and run-specific marker | `test_process_ownership_requires_binary_and_marker`, `test_stop_engine_leaves_foreign_process` |
| Container ownership needs exact name and run label | `test_container_ownership_requires_name_and_label`, `test_remove_owned_container_leaves_foreign_container` |
| Normal, watchdog, and stop/start paths enforce ownership | `test_close_leaves_foreign_container`, `test_watchdog_cleanup_leaves_foreign_container`, `test_watchdog_cleanup_leaves_foreign_process`, `test_stop_broker_requires_ownership`, `test_start_broker_requires_ownership` |
| Disposable runs use unique names and remove their own container and engine | `test_disposable_run_cleans_its_own_resources` |
| Parallel runs do not see each other's workflows, promises, or schedules | `test_two_disposable_runs_are_isolated` |
| A failed test process leaves no container, engine, or broker resources | `test_failed_child_cleans_up` |
| A terminated test process cleans up in its signal handler | `test_terminated_child_cleans_up` |
| A killed test process is cleaned by the watchdog | `test_killed_child_is_reaped_by_watchdog` |
| A half-started engine does not leave its broker behind | `test_half_started_engine_removes_broker`, `test_partial_container_start_cleans_owned_container` |
| A foreign container with a similar name is untouched | `test_disposable_run_does_not_touch_foreign_container` |
| Existing-broker state is unchanged after passing and failing runs | `test_existing_broker_preserves_state_after_success_and_failure` |
| Existing-broker runs remove only engine resources they created | `test_existing_broker_preserves_state_after_success_and_failure`, `test_existing_broker_does_not_delete_other_new_streams`, `test_cleanup_existing_removes_created_engine_consumers`, `test_cleanup_existing_leaves_earlier_and_foreign_resources` |
| Pre-existing engine resources are refused before engine start | `test_existing_broker_refuses_preexisting_engine_resources` |
| An engine that cannot connect anonymously is refused | `test_existing_broker_refuses_when_engine_cannot_authenticate` |
| An anonymous connection to a different account is refused | `test_existing_broker_refuses_when_anonymous_account_differs` |
| Missing engine resources after startup are detected | `test_verify_engine_resources_visible_detects_missing` |
| External changes to recorded state fail the run | `test_existing_broker_detects_state_change` |
| Missing container runtime fails or skips with its reason | `test_required_mode_container_runtime` |
| Missing engine binary fails or skips with its reason in both profiles | `test_required_mode_engine_binary`, `test_required_mode_engine_binary_existing_profile` |
| Unreachable broker fails or skips with its reason | `test_required_mode_broker_unreachable` |
| Missing existing-broker isolation configuration fails or skips | `test_required_mode_isolation_config` |
| Pre-existing engine resources fail or skip through required mode | `test_required_mode_existing_engine_resources` |
| Engine startup failure fails or skips through required mode | `test_required_mode_engine_start` |
