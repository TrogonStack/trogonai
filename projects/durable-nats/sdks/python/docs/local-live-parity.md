# Local and live parity

`Client.local()` is an in-memory implementation of the engine state machine.
It is useful for fast tests, and the recovery cases run the same definitions
against it and against a live engine. Local and live coverage prove different
things.

## Capability flags

`LocalNetwork.capabilities` is a `frozenset` of `LocalCapability` flags for
operations and versioned engine capabilities.
`LocalNetwork.unsupported_capabilities` holds the known flags that the local
backend does not implement.
`supports(operation)` answers a single check, and `missing_capability(operation)`
returns the missing flag or `None`.

An operation outside the supported set raises
`UnsupportedLocalOperationError` with status 400. The error carries the
operation name in `.operation` and the flag in `.capability` and `.flag`. An
operation name outside the known protocol surface raises the same type with
`.capability` set to `None`. It never returns a success response.

| Flag | Local meaning |
| --- | --- |
| `engine.info` | Supported. Returns `engine.info.v1` and the record metadata capabilities. |
| `object.state.v1`, `object.get`, `object.commit` | Supported. Versioned state and command receipts live in the local network until it closes. The [account example](../README.md#keep-application-state-across-workflow-runs) runs without a worker. |
| `object.invoke.v1`, `object.invoke` | Supported. [Actor workers](../README.md#submit-a-durable-actor-invocation) share state, FIFO admission and the payload budget with local objects. The local clock controls lease expiry. Closing the network discards its inboxes and results. |
| `object.coordination.v1` | Supported. [Actor coordination](api.md#durable_nats_sdkactors) includes child waits, ordered steering and queue inspection within the local network. |
| `object.turn.v1`, `object.turn.fifo.v1`, `object.turn`, `object.turn.commit` | Supported. [Exclusive turns](../README.md#run-exclusive-actor-turns) share a FIFO queue and lease per name and key on the same local network. The network clock controls waiter and lease expiry. The event loop schedules polling, renewal and acquisition timeouts. |
| `promise.settlement_sequence.v1` | Supported. Settled promises expose the origin-scoped `settlementSeq`, including timeout ordering and already-expired creates. |
| `task.attempt.v1` | Supported. Task records and acquire responses expose `attempt` across acquisition, release, lease expiry, suspension, and re-acquisition. |
| `promise.get`, `promise.create`, `promise.settle` | Supported promise state machine. |
| `promise.search` | Supported with a fixed `local-v1` inventory token. |
| `promise.register_listener`, `promise.register_callback` | Supported push listener and callback registration. |
| `promise.timeout` | Not supported. The engine applies broker-scheduled timeouts. |
| `task.get`, `task.create`, `task.acquire`, `task.release`, `task.suspend`, `task.fulfill`, `task.heartbeat` | Supported task lifecycle. |
| `task.search` | Not supported. |
| `task.fence`, `task.halt`, `task.continue` | Not supported. |
| `task.timeout` | Not supported. |
| `run.inspect` | Supported for compensation phase, wait, intervention, and terminal reasons. |
| `compensation.begin`, `compensation.action_report`, `compensation.intervention_open`, `compensation.resolve`, `compensation.get` | Supported. Compensation plans, action reports, intervention history, lease fencing, and root settlement are retained in memory. `run.compensation.v1` is advertised by `engine.info`. |
| `schedule.create`, `schedule.get`, `schedule.delete` | Supported schedule records. Local schedules do not fire cron occurrences. |
| `schedule.search`, `schedule.timeout` | Not supported. |
| `signal.send`, `signal.receive`, `signal.bind`, `signal.receipt`, `signal.close` | Not supported. Each raises `UnsupportedLocalOperationError` with the matching signal capability. |
| `debug.start`, `debug.stop`, `debug.reset`, `debug.tick`, `debug.snap` | Not supported. The engine returns 501 for these. |

The operation flags are local-only. They are separate from the engine's
`engine.info` capability negotiation, which a local worker can also answer.

## Durable timers and the controllable clock

`LocalNetwork` uses a `LocalClock` for timestamps and timer settlement.
`SystemClock` is the default. `ManualClock(start_ms)` starts at a chosen
instant and moves only through `advance_by_ms` or `advance_to_ms`.

A promise tagged `workflow:timer=true` is a durable timer. The local backend
stores it and schedules its settlement at `timeoutAt`; when the clock reaches
that instant the timer resolves and `settledAt` records the timeout instant.
A timer that is already due at creation resolves immediately. A timer settled
by another operation is removed from the timer set.

`ctx.sleep(duration)` writes a timer with `timeoutAt = now + duration` and
waits for the stored promise to settle. It does not sleep for the duration in
the worker process. The local clock or the engine settles the timer, so a
replacement worker reads the same outcome. A cancelled waiter does not cancel
the timer.

Pending timer tasks are bounded by `max_pending_timers`, default 1024. A
further pending timer is refused with status 429. Timer waiters share one
state event, so there is no waiter list to grow.

## Settlement sequence and task attempt

`settlementSeq` is absent while a promise is pending. Settlement assigns the
next integer in this local origin, starting at 1. Due timeouts are numbered in
`(timeoutAt, id)` order, and a promise created already expired receives a
number. An already-settled record without a number keeps it absent, and a
pending record that already carries a number is not renumbered.

`attempt` is absent until the first acquisition, which sets it to 1. Release
and lease expiry mark the attempt ended without changing it; the next
acquisition increments it, including a re-acquisition through `task.create`.
Suspend/resume keeps it, and a task created already fulfilled has no attempt.
The internal end marker is never exposed. The engine count is telemetry, not
a workflow branching input.

| Rule | Test |
| --- | --- |
| Pending promises have no sequence, and settlement order assigns 1 then 2 | `test_settlement_sequence_is_absent_until_settlement_and_follows_order` |
| Each local origin starts its sequence at 1 | `test_settlement_sequence_starts_at_one_per_local_origin` |
| Due timeouts are numbered by `(timeoutAt, id)` | `test_timeout_batch_assigns_settlement_sequence_by_timeout_then_id` |
| Every terminal state and an already-expired create receive a sequence | `test_every_terminal_state_and_expired_create_get_a_sequence` |
| An already-settled record keeps no sequence | `test_existing_settled_record_does_not_get_a_sequence` |
| A pending record with a sequence is not renumbered | `test_pending_record_with_a_sequence_is_not_renumbered` |
| `task.create` starts attempt 1, and a fulfilled task has no attempt | `test_task_create_starts_attempt_one_and_fulfilled_task_has_none` |
| First acquisition after targeted create starts attempt 1 | `test_first_acquisition_after_targeted_create_starts_attempt_one` |
| Release followed by acquisition increments attempt | `test_release_then_acquisition_increments_attempt` |
| Lease expiry followed by acquisition increments attempt | `test_lease_expiry_then_acquisition_increments_attempt` |
| Suspend and resume keep attempt | `test_suspend_resume_keeps_the_same_attempt` |
| Duplicate acquire and duplicate create do not advance attempt | `test_duplicate_acquire_and_create_do_not_advance_attempt` |
| `task.create` re-acquires a released task at the next attempt | `test_task_create_reacquires_released_task_at_next_attempt` |
| A pre-change task starts at attempt 1 | `test_pre_change_task_record_starts_at_attempt_one` |
| Local capability flags include both record metadata capabilities | `test_local_capability_flags_include_record_metadata` |
| Local `engine.info` advertises both capabilities | `test_local_engine_info_advertises_record_metadata` |
| The workflow context does not expose the engine count | `test_engine_attempt_is_not_exposed_on_workflow_context` |

## Payload limit

`LocalNetwork(payload_limit=...)` defaults to 1,048,320 bytes, the engine's
default broker state budget. `payload_limit=None` disables the check.

A mutation whose resulting local state is larger is refused with status 400
and the message `resulting state of N bytes exceeds the M byte payload limit`.
The local state is the JSON encoding of promises, tasks, schedules, listeners,
and callbacks, so its byte count is not the engine's storage layout. The
refusal leaves the state unchanged.

## Recovery cases

The case definitions live in `conformance/recovery/cases.json`. The Python
tests load that file and run every case once with `LocalNetwork` and once with
the live engine fixture.

| Case | Test |
| --- | --- |
| Shared recovery case | `test_shared_recovery_case` |
| Decoder rejection keeps Python-specific coverage | `test_decoder_rejection_keeps_python_specific_coverage` |

The shared decoder case is skipped in Python because the SDK does not yet
expose the structured decode error fields the fixture expects. Its existing
typed-rejection and no-reexecution behavior remains covered by the separate
Python-specific test.

Run the local half from `sdks/python`:

```bash
mise exec -- uv run --offline --extra dev pytest -q tests/test_recovery_parity.py
```

Run both halves with a disposable broker and an engine binary:

```bash
DURABLE_NATS_E2E=1 DURABLE_NATS_LIVE_REQUIRED=1 DURABLE_NATS_E2E_BINARY=/path/to/durable-nats mise exec -- uv run --offline --extra dev pytest -q tests/test_recovery_parity.py
```

## What local does not prove

- Local state transitions are an in-memory reimplementation, not the engine
  dispatcher.
- A local success does not exercise NATS subjects, JetStream redelivery,
  Connect HTTP, broker `max_payload`, or the outbox commit-vs-publish window.
- Local `promise.search` returns a fixed `local-v1` inventory token. It does
  not validate the engine's inventory token, so inventory checks in
  `replay_pending` are weaker locally.
- Local task operations do not cover every engine operation. Fencing behavior
  needs a live run.
- The durable signal inbox is not implemented locally. Signal callers must use
  the live engine or a fake `Network`.
- Local payload size is a JSON projection, not the engine's serialized state.

## Rules and tests

| Rule | Test |
| --- | --- |
| Every dispatched operation has a supported flag | `test_capability_flags_cover_every_dispatched_operation` |
| Every unsupported flag is reported | `test_local_capability_gaps_are_explicit` |
| An unsupported operation raises the typed error | `test_unsupported_operation_raises_typed_error_with_capability` |
| A signal operation raises the typed unsupported error with its capability | `test_local_signal_operations_are_typed_unsupported` |
| An unknown operation has no known flag | `test_unknown_operation_is_typed_without_a_capability` |
| Local discovery reports `engine.info.v1` and the record metadata capabilities | `test_local_engine_info_reports_supported_record_capabilities` |
| The payload refusal uses status 400 and the engine message | `test_local_payload_limit_returns_engine_status_and_message` |
| A payload refusal leaves state unchanged | `test_local_payload_limit_leaves_state_unchanged` |
| The payload limit is configurable | `test_local_payload_limit_is_configurable` |
| `payload_limit=None` disables the check | `test_payload_limit_none_disables_the_check` |
| Reads are not subject to the payload check | `test_reads_are_not_subject_to_the_payload_limit` |
| An error response is not replaced by a payload error | `test_error_response_is_not_replaced_by_a_payload_error` |
| Invalid payload limits are rejected | `test_invalid_payload_limit_is_rejected` |
| Invalid pending timer capacities are rejected | `test_invalid_pending_timer_capacity_is_rejected` |
| Pending timer tasks have a tested bound | `test_pending_timer_capacity_is_bounded` |
| An already-due timer does not consume pending capacity | `test_due_timer_does_not_consume_pending_capacity` |
| Non-timer promises do not consume pending capacity | `test_pending_timer_capacity_ignores_non_timer_promises` |
| Close prevents new timer tasks | `test_close_prevents_new_timer_tasks` |
| Timer task creation is idempotent | `test_start_timer_task_is_idempotent` |
| Cancelling a timer ignores the current task | `test_cancel_timer_ignores_the_current_task` |
| Settling a non-timer does not touch timer tasks | `test_settling_a_non_timer_does_not_touch_timer_tasks` |
| A timer task ignores a missing promise | `test_timer_task_ignores_a_missing_promise` |
| A timer task skips a settled promise | `test_timer_task_skips_a_settled_promise` |
| A timer task skips a non-timer promise | `test_timer_task_skips_a_non_timer_promise` |
| Waiting for a missing promise returns | `test_wait_for_promise_returns_for_a_missing_promise` |
| Waiting for a settled promise returns | `test_wait_for_promise_returns_for_a_settled_promise` |
| Waiting after close raises | `test_wait_for_promise_after_close_raises` |
| Missing task reads return 404 | `test_task_get_missing_returns_404` |
| An immediately settled target does not dispatch | `test_immediately_settled_target_does_not_dispatch` |
| The manual clock controls durable sleep | `test_manual_clock_controls_durable_sleep` |
| A timer survives its waiting engine task | `test_timer_survives_the_waiting_engine_task` |
| A timer fires with no waiter | `test_timer_promise_resolves_at_timeout_without_a_waiter` |
