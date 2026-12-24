# Error handling and decisions

The shared [error decision table](../../../../docs/error-decisions.md) defines
what a caller may safely do after each engine error reply. The
[machine-readable fixture](../../../../conformance/errors/decisions.json) is
the source of truth. `tests/error_decisions_test.rs` feeds every fixture
reply through the SDK and checks that the observable outcome maps to the
same decision.

## Transport coverage

The conformance test drives the NATS request transport through `Transport`
with a scripted `Network`, and the Connect/HTTP transport through
`ConnectNetwork` with a local HTTP server. Worker recovery is exercised
against both transports. The NATS no-responders case uses
`network::decode_nats_message`, the same helper `NatsNetwork::send` calls.

## What to do for each decision

| Decision | What the caller sees | What to do |
| --- | --- | --- |
| `correct_request` | `ClientError::ServerError { code: 400, .. }` for malformed input, or `ClientError::PayloadTooLarge` for a state or transport limit. | Fix the request. Do not repeat the same request identity. See [Payload limits](payload-limits.md). |
| `retry_same_identity` | NATS no responders: `ClientError::ServerError { code: 503, .. }`. HTTP connection refused: `ClientError::NetworkError`. HTTP 503: `ClientError::ServerError { code: 503, .. }`. Discovery wraps transient failures in `ClientError::EngineUnavailable`. | Retry the same durable request identity, not a new logical operation. |
| `reconcile` | 404: `ClientError::ServerError { code: 404, .. }`. Lease conflict: `ClientError::LeaseLost(TaskLease)` on fulfill, release, and suspend, and `ClientError::ServerError { code: 409, .. }` on acquire. Heartbeat: `Ok(())` even when nothing was renewed. Unrecognized reply: `ClientError::MalformedReply` or `ClientError::ServerError` for which `is_ambiguous_reply()` is true. Local timeout: `ClientError::AwaitTimeout` on NATS and `ClientError::RequestTimeout { millis }` on HTTP. | Read the durable promise, task, or journal before deciding. A 200 heartbeat is not proof of renewal. |
| `park` | `ClientError::CodecError` for invalid JSON or `ClientError::Base64Error` for invalid base64 in stored bytes. | Stop this item and keep the worker alive. Do not settle it as an application result. |
| `stop` | No fixture row requires this. | Use an application-level fatal decision when the error is unrecoverable. |

Signal refusals with an engine `data.code` are `ClientError::ServerReply`.
`data_code()` distinguishes the corrected-request cases (`expired` and
`generation_closed`) from retryable capacity (`inbox_full`) and conflicts
that must be reconciled (`conflict`, `workflow_finished`).
`server_reply_data()` keeps the full payload, including the original receipt
for a send conflict. Connect engines attach the same fields as a typed
signal error detail; the SDK uses it first and falls back to the legacy
formatted message for older Connect engines. See
[Signal inbox](signals.md#errors).

`ClientError::is_ambiguous_reply()` identifies replies this SDK revision does
not recognize: a `MalformedReply`, or a `ServerError` whose status is outside
the engine contract. Check it before `is_infrastructure()`. The worker clears
the local attempt count and leaves the task untouched for reconciliation
instead of releasing it, settling it, or invoking the handler again in that
worker.

```rust
use durable_nats_sdk::error::ClientError;

fn needs_reconciliation(error: &ClientError) -> bool {
    error.is_ambiguous_reply()
}
```

## Outcomes by fixture entry

| Entry | NATS | HTTP | Agreement |
| --- | --- | --- | --- |
| `malformed_input_request` | `ClientError::ServerError { code: 400, .. }` | Same | Agrees. Worker 4xx retry is a known disagreement. |
| `malformed_input_envelope` | `ClientError::ServerError { code: 400, .. }` | Same | Agrees. |
| `quota_state_payload_limit` | `ClientError::PayloadTooLarge { kind: State, status: 400, .. }` | Same | Agrees. See [Payload limits](payload-limits.md). |
| `unavailable_engine_nats_no_responder` | `ClientError::ServerError { code: 503, .. }` | Not applicable | Fixed: the NATS status message is recognized before the empty payload is parsed. |
| `unavailable_engine_http_connect` | Not applicable | `ClientError::NetworkError` | Agrees. |
| `unavailable_engine_http_503` | Not applicable | `ClientError::ServerError { code: 503, .. }` | Agrees. `task_fulfill` retries this case up to five times. |
| `missing_evidence_promise_get` | `ClientError::ServerError { code: 404, .. }` | Same | Agrees. The worker treats 404 as the end of the journal. |
| `missing_evidence_task_acquire` | `ClientError::ServerError { code: 404, .. }` | Same | Agrees. The worker clears attempts and skips the handler. |
| `lease_conflict_fulfill` | `ClientError::LeaseLost(TaskLease)` | Same | Agrees. The worker stops the heartbeat and abandons the attempt. |
| `lease_conflict_suspend` | `ClientError::LeaseLost(TaskLease)` | Same | Agrees. The worker abandons without releasing or settling. |
| `lease_conflict_heartbeat` | `Ok(())` | `Ok(())` | Known disagreement: 200 does not prove renewal. |
| `corrupt_payload_value_decode` | `ClientError::CodecError` or `ClientError::Base64Error` | Same | Known disagreement: the worker rejects the task instead of parking it. |
| `unknown_future_error` | `ClientError::ServerError { code: 418, .. }` with `is_ambiguous_reply()` true | `ClientError::MalformedReply` with `is_ambiguous_reply()` true | Fixed: neither transport authorizes a retry, and the worker leaves the task for reconciliation. |
| `local_wait_timeout` | `ClientError::AwaitTimeout` | `ClientError::RequestTimeout { millis }` | Known disagreement: the worker releases for redelivery instead of reconciling first. |

## Known disagreements

These are checked on every test run. Each one asserts the current behavior and
will fail when the SDK is brought in line with the table.

- 4xx replies other than a payload-limit refusal have no distinct error
  types. `ClientError::ServerError` carries the numeric status for malformed
  input, missing state, and unknown statuses. `ClientError::NotFound` exists
  but is constructed by replay code, not by the transport.
- A 4xx other than a payload-limit refusal on a step write is charged to the
  application retry policy, so the function can run again instead of waiting
  for a corrected request. `ClientError::PayloadTooLarge` is never retried.
- A heartbeat 200 is accepted even though the engine can skip stale items, so
  the caller must read task state.
- The worker settles corrupt task input as rejected instead of parking it for
  an operator.
- A local wait timeout releases the task for redelivery instead of reading
  durable state first. The release is lease recovery, not authorization to
  repeat an external effect.

## Losing task ownership

The engine can end one acquisition's ownership before the lease expires. A
settlement from the old owner then receives a recognized 409 `conflict`:
`task.fulfill`, `task.suspend`, and `task.release` all report the same fencing
condition. `task.fulfill` returns the same 409 when the task's promise is no
longer pending, for example after it timed out or was settled by another
caller. The worker cannot tell the two apart from the reply and handles both
the same way.

When the worker sees that conflict it:

- stops heartbeating that task version immediately, without disturbing a newer
  version of the same task id;
- does not retry the settlement and does not send another settlement for the
  task version;
- does not invoke the handler again for that acquisition;
- does not charge the conflict to the application retry policy; and
- logs one warning with the task id and version, and leaves the task for a
  later acquisition.

A heartbeat is not a liveness proof. The engine returns 200 for a stale
heartbeat, so the worker cannot rely on it to detect the fence. A synthetic 409
on `task.heartbeat` is treated as lost ownership. Because that batched reply
cannot name a task, the worker stops every heartbeat in the batch and abandons
those attempts without settling or releasing them.

An acquire that loses a race receives `409`, runs no handler, and logs one
warning with the requested task id and version.

## Retry policy mismatch

`ClientError::RetryPolicyMismatch` means the engine retained a run-wide
application retry budget under a different policy id. The worker rejects the
run instead of executing under that budget. It does this both when the
acquire reply already names a different policy and when a retry release
returns 409 with `data.code == "retry_policy_mismatch"`.

The rejection value carries `workflow:error: retry_policy_mismatch`. The
variant exposes `task_id`, `version`, `expected_policy_id`, and
`provided_policy_id` when the engine supplied them. Policy migration is not
provided; start a new run to change the policy.
`retained_policy_mismatch_rejects_before_the_handler_runs` and
`release_mismatch_is_a_terminal_typed_rejection` pin both paths.

A direct `promise.settle` is idempotent: the engine answers `200` with the
first settlement when the promise was already settled, so that reply is not a
fence signal. A task-scoped `409` cannot distinguish lost ownership from a
promise that is no longer pending, and the worker handles both the same way.

An unrecognized reply is not a fence. It keeps the reconciliation handling
described above, and the worker does not treat it as a known 409.

Handler authors must assume their side effects may run again on another
worker. The execution limit is not a handler timeout: it does not stop the
handler, and an external effect may have happened before the worker loses
ownership. Make effects idempotent, or reconcile the provider state with a
stable key before retrying them. See [retries](retries.md) for the retry
budget and [mutation outcomes](../../../../docs/mutation-outcomes.md) for the
engine's fencing model.
