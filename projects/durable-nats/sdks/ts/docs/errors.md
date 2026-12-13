# Error handling and decisions

The shared [error decision table](../../../docs/error-decisions.md) defines
what a caller may safely do after each engine reply. The
[machine-readable fixture](../../../conformance/errors/decisions.json) is the
source of truth. `test/errorDecisions.test.ts` replays every entry through the
SDK transports and worker, and checks that the observable outcome maps to the
same decision.

## Transport coverage

Ordinary client and worker RPC uses the Connect/HTTP transport.
`NatsNetwork` is used for work delivery, `debug.*` and unknown request kinds,
and the NATS request path. The conformance test drives both transports with
the fixture replies. Worker recovery is checked on both transports for every
entry that lists both.

## What to do for each decision

| Decision | What the caller sees | What to do |
| --- | --- | --- |
| `correct_request` | `Error` with `response.head.status` 400, 401, 403, 422, or 501 | Fix the request. Do not repeat the same request identity. |
| `retry_same_identity` | `NetworkError` for NATS no responders or HTTP connection refusal; `Error` with status 503 | Retry the same durable request identity, not a new logical operation. |
| `reconcile` | `Error` with status 404 or 409; `LeaseLostError`; `UnrecognizedReplyError`; `NetworkError` for a local wait timeout; a heartbeat 200 | Read the durable promise, task, or journal before deciding. A 200 heartbeat is not proof of renewal. |
| `park` | `ValueDecodeError` in worker and replay paths, or a codec `SyntaxError` in client result paths | Stop this item and keep the worker alive. Do not settle it as an application result. |
| `stop` | No fixture row requires this. | Use an application-level fatal decision when the error is unrecoverable. |

Signal refusals are the exception to a status-only reading. `expired`
(410) and `generation_closed` (409) are `correct_request` when
`signalErrorCode(error)` returns that code; `conflict` and
`workflow_finished` (409) stay `reconcile`. The Connect transport carries
the engine code in the error message and maps it back to the same status as
NATS. See [signals.md](signals.md#errors).

## Decode failures before a handler starts

After the worker acquires a task, and before it constructs or invokes the
handler, it decodes the task input and the retained payloads of every child
in the acquire preload list. It decodes each child `param`, and for each
settled child the `value`. A pending child's `value` is not read. A rejected,
canceled, or timed-out child's `value` is read so the handler can receive the
rejection. A non-resolved value marked `workflow:error: interrupted` is not
decoded; the handler receives `InterruptedError` for that child.

If any of those decodes fails, the worker settles the task as `rejected` with
`workflow:error: decode_failed`, `workflow:decode_field` set to `param` or
`value`, and `workflow:decode_promise_sha256` identifying the promise. The
handler is not invoked, no child promise is created or settled, and the task
is not released.

Values that are not in the preload list are still decoded when the handler
reads them. A corrupt child value discovered at that point fails the workflow
before the handler's later steps run. A preloaded child value that passes
preflight is decoded once, and the decoded value is reused when the handler
reaches that child.

## Child argument encoding failures

`ctx.step`, `ctx.beginStep`, `ctx.rpc`, and `ctx.detached` encode the child
argument list before the child effect is yielded. If the codec throws, the
same error is thrown from that call in the handler. No child promise or task
is created and nothing is written for that step. The handler can catch the
error and continue, and a later valid step still runs.

## Unrecognized replies

`UnrecognizedReplyError` is raised when the reply is outside the engine
contract this SDK revision recognizes: an unlisted status, an unknown Connect
code, an unknown operation kind, a reply for a different operation, or a body
that is not the documented shape.

| Field | Meaning |
| --- | --- |
| `transport` | `"nats"` or `"http"` |
| `reason` | `status`, `code`, `kind`, `operation`, or `malformed_body` |
| `status` | The status carried by the reply, when one exists |
| `kind` | The operation the SDK requested |
| `replyKind` | The operation named by the reply, when it differs |
| `code` | The Connect error code, when one was present |
| `data` | The raw reply payload |

The worker clears the local attempt count and leaves the task untouched for
reconciliation. It does not release the task, settle a promise, create another
task, or invoke the handler again for that delivery.

`isInfrastructureError` returns false for an unrecognized status, kind,
operation, or Connect code. A malformed transport body keeps the historical
infrastructure classification for compatibility, but worker paths check
`isUnrecognizedReply` first, so that classification never authorizes a retry.

## Outcomes by fixture entry

| Entry | NATS | HTTP | Agreement |
| --- | --- | --- | --- |
| `malformed_input_request` | `Error` with `response.head.status` 400 | `Error` with status 400 | Agrees. |
| `malformed_input_envelope` | `Error` with status 400 for an envelope; `UnrecognizedReplyError` for non-JSON | `Error` with status 400 for a Connect error; `UnrecognizedReplyError` for a non-JSON or malformed error body | Agrees. |
| `quota_state_payload_limit` | `PayloadTooLargeError` with status 400 | `PayloadTooLargeError` with status 400 | Agrees. See [Payload limits](payload-limits.md). |
| `unavailable_engine_nats_no_responder` | `NetworkError` with a no-responders message | Not applicable | Agrees. |
| `unavailable_engine_http_connect` | Not applicable | `NetworkError` wrapping the fetch failure | Agrees. |
| `unavailable_engine_http_503` | Not applicable | `Error` with status 503; `isInfrastructureError` is true | Agrees. |
| `missing_evidence_promise_get` | `Error` with status 404 | `Error` with status 404 | Agrees. `isNotFound` is the only helper. |
| `missing_evidence_task_acquire` | `Error` with status 404 | `Error` with status 404 | Agrees. The worker clears attempts and skips the handler. |
| `lease_conflict_fulfill` | `Error` with status 409; `LeaseLostError` in the worker | Same | Agrees. The worker abandons without release or settlement. |
| `lease_conflict_suspend` | `Error` with status 409; `LeaseLostError` from `sendTaskSuspend` | Same | Agrees. The worker abandons without release or settlement. |
| `lease_conflict_heartbeat` | No error; the 200 is accepted | No error; the 200 is accepted | Known disagreement: a 200 does not prove renewal. |
| `corrupt_payload_value_decode` | `SyntaxError` from the client codec; `ValueDecodeError` in worker and replay paths | Same | Known disagreement: the worker rejects the task instead of parking it. |
| `unknown_future_error` | `UnrecognizedReplyError` with status 418 | `UnrecognizedReplyError` with status 400 and code `future_code` | Fixed: neither transport authorizes a retry. |
| `local_wait_timeout` | `NetworkError` | `NetworkError` | Known disagreement: the worker releases for redelivery instead of reconciling first. |
| `signal_send_expired` | `Error` status 410, code `expired` | `Error` status 410, code recovered from the Connect message | Agrees. `correct_request` comes from the code, not the status. |
| `signal_send_generation_closed` | `Error` status 409, code `generation_closed` | Same status and code | Agrees. `correct_request`. |
| `signal_bind_generation_closed` | `Error` status 409, code `generation_closed` | Same status and code | Agrees. `correct_request`. |
| `signal_inbox_full` | `Error` status 429, code `inbox_full` | Same status and code | Agrees. `retry_same_identity`. |
| `signal_send_conflict` | `Error` status 409, code `conflict` | Same status and code | Agrees. `reconcile`. |
| `signal_send_workflow_finished` | `Error` status 409, code `workflow_finished` | Same status and code | Agrees. `reconcile`. |
| `signal_bind_conflict` | `Error` status 409, code `conflict` | Same status and code | Agrees. `reconcile`. |
| `signal_bind_workflow_finished` | `Error` status 409, code `workflow_finished` | Same status and code | Agrees. `reconcile`. |
| `signal_receipt_missing` | `Error` status 404 | Same status | Agrees. `reconcile`. |

## Known disagreements

These behaviors are asserted on every test run. Each assertion fails when the
SDK is changed, so the decision can be revisited explicitly.

- A heartbeat 200 is accepted as lease renewal even though the engine can skip
  stale items. Read the task state, version, and pid instead.
- Corrupt task input is settled as `rejected` instead of being parked for an
  operator. The task and promise become terminal.
- A local wait timeout releases the task for redelivery. The release is lease
  recovery, not authorization to repeat an external effect.
- Recognized 4xx replies other than a payload-limit refusal all use the plain
  `Error` type. A caller must inspect `response.head.status` to tell
  `correct_request` from `reconcile`. The payload-limit case is pinned by
  `maps the engine state refusal`, `maps the Connect state refusal`, and the
  `quota_state_payload_limit` row in `test/errorDecisions.test.ts`.
- A malformed transport body keeps the legacy infrastructure classification.
  The worker still treats it as an unrecognized reply and stops the attempt.

## Losing task ownership

A recognized 409 on `task.fulfill`, `task.suspend`, or `task.release` raises
`LeaseLostError`. The worker stops heartbeating that task version, does not
retry or send another settlement, does not invoke the handler again for that
acquisition, and does not charge the conflict to the application retry
policy. It logs one warning with the task ID.

A 409 on `task.heartbeat` also stops the heartbeat, logs a warning, and
blocks settlement for that task version. A 200 heartbeat is not a liveness
proof, so the first recognized settlement conflict remains the authoritative
fence.

A 409 carrying `compensation_open` is not lease loss. It maps to
`CompensationOpenError` and means the engine is holding root settlement
until the compensation record reaches a terminal outcome. Other
compensation refusals map to their typed `CompensationError` subclass, and
`compensation_plan_conflict`, `resolution_conflict`,
`invalid_compensation_plan`, `invalid_resolution`, and
`compensation_action_not_found` retain the structured record when the engine
returns one.

An unrecognized reply is not a fence. It keeps the reconciliation handling
described above, and the worker does not treat it as a known 409.

An engine started with `--task-execution-limit` can fence an old owner this
way. See [Losing ownership](worker.md#losing-ownership) for what an
application sees and what a step author must assume.
