# Local and live parity

`Client::local()` and a `Worker` using `LocalNetwork` run entirely in process.
They are for fast tests. A local pass is not an engine qualification.

## Capability flags

`LocalNetwork::capabilities()` reports what this backend can prove. An
operation outside the local protocol surface rejects with
`LocalUnsupportedOperationError` instead of returning a silent success. The
error carries the operation, the capability when one exists, and status 400.

The flags and rejections are pinned by `tests/local_parity_test.rs`
(`reports_the_explicit_capability_flags`,
`disabling_the_payload_limit_reports_the_capability_gap`,
`answers_engine_discovery_with_the_local_capability`,
`rejects_an_unknown_operation_with_a_typed_error`,
`rejects_task_search_with_the_capability_that_is_missing`,
`supports_operation_matches_the_capability_surface`).

| Flag | Local behavior |
| --- | --- |
| `durableTimers` | True. Timer promises settle when the controllable clock reaches `timeout_at`, and ordinary promises time out. No request or wall-clock sleep is needed. |
| `taskHeartbeat` | True. `task.heartbeat` renews the lease deadline only for the matching task, version, and pid. |
| `promiseSettlementSequence` | True. Settled promises expose the origin-scoped `settlement_seq`, including timeout ordering and already-expired creates. |
| `taskAttempt` | True. Task records and acquire responses expose the engine-style attempt count. |
| `taskRetryAccounting` | False by default. `with_retry_accounting(true)` emulates the run-wide retry envelope and advertises `task.retry_accounting.v1`. |
| `taskSearch` | False. `task.search` is rejected with the capability that is missing. |
| `scheduleExecution` | True. Stored schedules are dispatched when due by the local cron loop. |
| `engineDiscovery` | True. `engine.info` is answered locally, including the settlement-sequence and task-attempt capabilities. It includes `task.retry_accounting.v1` only when retry accounting is enabled. |
| `payloadLimit` | True when `with_payload_limit(Some(limit))` is used. State writes are checked against the serialized local state and rejected with `ClientError::PayloadTooLarge` with status 400 above the limit. It is false when the limit is `None`. |

The heartbeat behavior is pinned by
`renews_the_lease_recorded_by_a_local_heartbeat`. The timer behavior is pinned
by `settles_a_timer_from_the_controllable_clock_without_a_request`. The
payload behavior is pinned by
`rejects_a_write_with_the_engine_status_and_leaves_no_partial_state`,
`does_not_emit_listener_traffic_for_a_write_rejected_by_the_limit`, and
`default_payload_limit_matches_the_engine_budget`. The typed local error is
also pinned by `local_state_limit_returns_the_typed_error_and_leaves_no_state`
in `tests/payload_limits_test.rs`. Retry accounting is pinned
by `local_retry_accounting_is_opt_in`,
`local_retry_envelope_is_exposed_and_mismatch_is_typed`, and
`local_retry_is_not_acquirable_before_its_due_time`.

## What local does not prove

- Local state lives in the `LocalNetwork` instance. A replacement worker in a
  recovery case uses that same retained instance; a real process crash loses
  it. Local runs do not prove JetStream persistence or process-loss recovery.
- Local delivery is an in-process subscription. It does not exercise NATS
  reconnects, redelivery timing, broker limits, Connect-RPC, or engine
  admission.
- Local timers use `MockClock`. They do not exercise the engine timer wheel,
  late timer handling, or broker delay.
- The decoder failure case proves the worker settles malformed input once. It
  does not prove broker-level payload limits.

## Recovery cases

The language-neutral cases live in `conformance/recovery/cases.json`. The
Rust runner in `tests/recovery_test.rs` builds each workflow from that fixture
for both backends and checks the root state, result or error, per-step
executions, and provider calls. `local_recovery_cases` runs every case against
`LocalNetwork`. An unrecognized workflow shape fails fixture parsing, which
`unrecognized_case_shapes_fail_the_runner` pins. A local capability gap is
reported as an error rather than a pass by
`local_runner_reports_capability_gaps_instead_of_passing`.

Run the local cases from `sdks/rust/durable-nats-sdk`:

```sh
mise exec -- cargo test --test recovery_test
```

Run the same cases against a disposable live engine. Set
`DURABLE_NATS_E2E_BINARY` to a built `durable-nats` executable and
`DURABLE_NATS_LIVE_REQUIRED=1` so a missing prerequisite fails instead of
skipping:

```sh
DURABLE_NATS_LIVE_REQUIRED=1 mise exec -- cargo test --test recovery_test -- --ignored
```

The recovery plane in `conformance/interop/matrix.json` keeps same-SDK
affinity: a Rust run is qualified only on the Rust local backend and a live
engine, never against another SDK's journal.
