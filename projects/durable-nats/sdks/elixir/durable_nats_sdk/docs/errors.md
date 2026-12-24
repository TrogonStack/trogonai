# Error handling and decisions

The shared [error decision table](../../../../docs/error-decisions.md) defines
what a caller may safely do after each engine error reply. The
[machine-readable fixture](../../../../conformance/errors/decisions.json) is
the source of truth. `test/durable_nats/error_decisions_test.exs` feeds every
fixture reply through the SDK and checks that the observable outcome maps to
the same decision.

## Transport coverage

Ordinary client and worker RPC uses the Connect/HTTP transport. The NATS
request transport is used by opt-in engine discovery, and the conformance test
also drives it directly to cover the NATS reply shapes. Worker RPC is HTTP
only, so worker recovery is checked against the HTTP outcomes.

Signal refusals preserve the engine status and `data.code` on both transports.
The [signal inbox guide](signals.md) lists each code, the Connect message
recovery, and the code/HTTP status validation.

## What to do for each decision

| Decision | What the caller sees | What to do |
| --- | --- | --- |
| `correct_request` | `{:error, {400, kind, data}}`; `DurableNats.RequestError` through `Context` | Fix the request. Do not repeat the same request identity. |
| `retry_same_identity` | NATS no responders: `{:error, {503, kind, description}}`. HTTP connection refused: `{:error, %Req.TransportError{reason: :econnrefused}}`. HTTP 503: `{:error, {503, kind, data}}`. Discovery wraps these in `DurableNats.EngineUnavailableError`. | Retry the same durable request identity, not a new logical operation. |
| `reconcile` | 404: `{:error, {404, kind, data}}`. Settlement conflict: `{:error, {409, kind, data}}`. Suspend conflict: `DurableNats.LeaseLostError`. Heartbeat: `{:ok, response}` even when nothing was renewed. Unrecognized reply: `{:error, {:unrecognized_reply, details}}`, or a NATS status for which `Client.unrecognized_reply?/1` is true. Local timeout: `{:error, :timeout}` or `{:error, {:request_timeout, timeout_ms, kind}}`. | Read the durable promise, task, or journal before deciding. A 200 heartbeat is not proof of renewal. |
| `park` | `Codec.decode_args_safe/1` returns `{:error, exception}` for corrupt stored bytes. | Stop this item and keep the worker alive. Do not settle it as an application result. |
| `stop` | No fixture row requires this. | Use an application-level fatal decision when the error is unrecoverable. |

`Client.unrecognized_reply?/1` identifies replies this SDK revision does not
recognize. `Client.infrastructure_error?/1` returns false for them, so a
caller must not treat them as a retryable infrastructure failure. The worker
clears the local attempt count and leaves the task untouched for
reconciliation instead of releasing it, settling it, or invoking the handler
again in that worker.

## Child outcomes

A child workflow that settles as `rejected`, `rejected_timedout`, or
`rejected_canceled` is returned to the parent as
`{:error, %DurableNats.ChildRejectedError{child_id: id, state: state, reason: reason}}`.
The `state` is the settled promise state, and `reason` is the decoded rejection
value. For a protected failure, `Exception.message/1` and Inspect output use
only the failure `name` and `message`; the structured reason stays available
on the error.

| Rule | Test |
| --- | --- |
| A rejected child returns `ChildRejectedError` with its child ID, state `"rejected"`, and decoded reason | `a rejected child returns ChildRejectedError with a decoded reason` |
| A later attempt reads the same error from the settled child | `a later attempt reads a settled rejected child as ChildRejectedError` |
| Read-only replay returns the same error and keeps the recorded rejection outcome | `read-only replay returns ChildRejectedError and records the rejected outcome` |
| The local backend returns the same error | `the local backend returns ChildRejectedError for a rejected child` |
| A timed-out child returns the error with state `"rejected_timedout"` | `a timed-out child returns ChildRejectedError with its state` |
| A canceled child returns the error with state `"rejected_canceled"` and its decoded reason | `a canceled child returns ChildRejectedError with its state` |
| Read-only replay returns the timed-out state | `read-only replay returns ChildRejectedError for a timed-out child` |
| Read-only replay returns the canceled state and decoded reason | `read-only replay returns ChildRejectedError for a canceled child` |
| A resolved child still returns `{:ok, value}` | `a resolved child still returns its decoded value` |
| An interrupted child still returns `InterruptedError` | `an interrupted child still returns InterruptedError` |
| A settled sleep still returns `{:ok, nil}` | `a settled sleep still returns ok nil` |
| A timer settled by the local clock still returns `{:ok, nil}` | `a timer settled by the local clock still returns ok nil` |
| `Exception.message/1` names the child ID, settlement state, and inspected reason | `the error message names the child id, settlement state, and inspected reason` |
| `Handle.result_value/2` returns the same error with state `"rejected"` for a rejected child | `handle result_value returns ChildRejectedError for a rejected child` |
| `Handle.result_value/2` keeps timeout and cancellation tagged tuples | `handle result_value keeps timeout and cancellation tagged tuples` |

## Outcomes by fixture entry

| Entry | NATS | HTTP | Agreement |
| --- | --- | --- | --- |
| `malformed_input_request` | `{:error, {400, kind, data}}` | `{:error, {400, kind, message}}` | Agrees. Worker 4xx retry is a known disagreement. |
| `malformed_input_envelope` | `{:error, {400, kind, data}}` | `{:error, {400, kind, message}}` | Agrees. |
| `quota_state_payload_limit` | `{:error, {400, kind, data}}` | `{:error, {400, kind, message}}` | Agrees. Worker 4xx retry is a known disagreement. |
| `unavailable_engine_nats_no_responder` | `{:error, {503, kind, description}}` | Not applicable | Agrees. |
| `unavailable_engine_http_connect` | Not applicable | `{:error, %Req.TransportError{reason: :econnrefused}}` | Agrees. |
| `unavailable_engine_http_503` | Not applicable | `{:error, {503, kind, message}}` | Agrees. |
| `missing_evidence_promise_get` | `{:error, {404, kind, data}}` | `{:error, {404, kind, message}}` | Agrees. The worker treats 404 as the end of the journal. |
| `missing_evidence_task_acquire` | `{:error, {404, kind, data}}` | `{:error, {404, kind, message}}` | Agrees. The worker clears attempts and skips the handler. |
| `lease_conflict_fulfill` | `{:error, {409, kind, data}}` | `{:error, {409, kind, message}}` | Agrees. `Client.lease_lost?/1` recognizes the conflict, and the worker stops the heartbeat and abandons the attempt. |
| `lease_conflict_suspend` | `{:error, {409, kind, data}}` | `{:error, {409, kind, data}}` | Agrees. The worker raises `DurableNats.LeaseLostError` and abandons without releasing or settling. |
| `lease_conflict_heartbeat` | `{:ok, response}` | `{:ok, response}` | Known disagreement: 200 does not prove renewal. |
| `corrupt_payload_value_decode` | `Jason.DecodeError` or `ArgumentError` from `Codec` | Same | Known disagreement: the worker rejects the task instead of parking it. |
| `unknown_future_error` | `{:error, {418, kind, data}}`, with `Client.unrecognized_reply?/1` true | `{:error, {:unrecognized_reply, details}}` | Fixed: neither transport authorizes a retry, and the worker leaves the task for reconciliation. |
| `local_wait_timeout` | `{:error, :timeout}` | `{:error, {:request_timeout, timeout_ms, kind}}` | Known disagreement: the worker releases for redelivery instead of reconciling first. |

## Known disagreements

These are checked on every test run. Each one asserts the current behavior and
will fail when the SDK is brought in line with the table.

- 4xx replies have no distinct error types. A caller must inspect the numeric
  status to tell a malformed request from a quota refusal, and the type cannot
  distinguish `correct_request` from `stop`.
- A 4xx on a step write is charged to the application retry policy, so the
  function can run again instead of waiting for a corrected request.
- A heartbeat 200 is accepted even though the engine can skip stale items, so
  the caller must read task state.
- The worker settles corrupt task input as rejected instead of parking it for
  an operator.
- A local wait timeout releases the task for redelivery instead of reading
  durable state first.

## Losing task ownership

The engine can end one acquisition's ownership before the lease expires when
it runs with `--task-execution-limit`. A settlement from the old owner then
receives a recognized 409 `conflict`: `task.fulfill`, `task.suspend`,
`task.release`, and `task.halt` all report the same fencing condition.
`task.fulfill` returns the same 409 when the task's promise is no longer pending,
for example after it timed out or was settled by another caller. The worker
cannot tell the two apart from the reply and handles both the same way.

When the worker sees that conflict it:

- stops heartbeating that task version immediately;
- does not retry the settlement and does not send another settlement for the
  task version;
- does not invoke the handler again for that acquisition;
- does not charge the conflict to the application retry policy; and
- logs the lost ownership, and leaves the task for a later acquisition.

A heartbeat is not a liveness proof. The engine returns 200 for a stale
heartbeat, so the worker cannot rely on it to detect the fence. The first
recognized settlement conflict is the signal.

An unrecognized reply is not a fence. It keeps the reconciliation handling
described above, and the worker does not treat it as a known 409.

Handler authors must assume their side effects may run again on another
worker. The execution limit is not a handler timeout: it does not stop the
handler, and an external effect may have happened before the worker loses
ownership. Make effects idempotent, or reconcile the provider state with a
stable key before retrying them. See [retries](retries.md) for the retry
budget and [interrupted effects](../../../../docs/lease-limits.md) for the
engine's marker behavior.
