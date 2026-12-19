# Error decisions

An application that receives an error needs to know what it may safely do
next. This guide is the decision table for the NATS request transport and the
Connect/HTTP transport. The machine-readable form is
[`conformance/errors/decisions.json`](../conformance/errors/decisions.json);
the raw replies are in
[`conformance/errors/observed.json`](../conformance/errors/observed.json).

The table covers malformed requests, admission limits, unavailable engines,
missing state, lease conflicts, corrupt stored values, unknown future replies,
and local wait timeouts. It uses the status mapping in
[mutation outcomes](mutation-outcomes.md) and
[RPC protocols](rpc-protocols.md): NATS carries `head.status`, Connect carries
an HTTP status and a Connect error code, and `task.suspend` status 300 is a
successful preload response.

## Decision table

`Mutation may have applied` is deliberately conservative. It is true when the
reply alone cannot prove whether the mutation committed. `Effect authorized`
means the error reply itself authorizes another irreversible effect. It is
false for every row: even a retry with the same identity relies on the original
request identity and durable state, not on the error.

| Condition id | NATS wire reply | Connect/HTTP wire reply | Mutation may have applied | Safe next action | Effect authorized | Evidence |
| --- | --- | --- | --- | --- | --- | --- |
| `malformed_input_request` | `promise.settle` envelope, status 400, string `data` | 400 `invalid_argument` | no | `correct_request` | no | observed |
| `malformed_input_envelope` | status 400, empty `kind` and `corrId`, string `data` | 400 `invalid_argument` | no | `correct_request` | no | observed |
| `quota_state_payload_limit` | `promise.create` envelope, status 400, string `data` | 400 `invalid_argument` | no | `correct_request` | no | observed |
| `unavailable_engine_nats_no_responder` | NATS 503 status header, empty payload | not applicable | no | `retry_same_identity` | no | observed |
| `unavailable_engine_http_connect` | not applicable | connection refused, no HTTP response | no | `retry_same_identity` | no | observed |
| `unavailable_engine_http_503` | not applicable | 503 `unavailable` | no for engine CAS exhaustion | `retry_same_identity` | no | source |
| `missing_evidence_promise_get` | `promise.get` envelope, status 404, string `data` | 404 `not_found` | no | `reconcile` | no | observed |
| `missing_evidence_task_acquire` | `task.acquire` envelope, status 404, string `data` | 404 `not_found` | no | `reconcile` | no | observed |
| `lease_conflict_task_acquire_version_mismatch` | `task.acquire` status 409 with `data.reason` set to `version_mismatch` | 409 `already_exists` with the version refusal code | no | `correct_request` | no | observed |
| `lease_conflict_fulfill` | `task.fulfill` envelope, status 409, string `data` | 409 `already_exists` | yes | `reconcile` | no | observed |
| `lease_conflict_suspend` | `task.suspend` envelope, status 409, string `data` | 409 `already_exists` | yes | `reconcile` | no | observed |
| `lease_conflict_heartbeat` | `task.heartbeat` envelope, status 200, empty object | 200 with `status: 200` | yes | `reconcile` | no | observed |
| `corrupt_payload_value_decode` | `promise.get` envelope, status 200, promise with opaque `param.data` | 200 with the same opaque value | no | `park` | no | observed |
| `unknown_future_error` | synthetic status 418, string `data` | synthetic 400 with unknown code `future_code` | yes | `reconcile` | no | source |
| `local_wait_timeout` | no reply, client stopped waiting | no reply, client stopped waiting | yes | `reconcile` | no | sdk_local |
| `signal_inbox_full` | `signal.send` status 429, object `data` with `code: inbox_full` | 429 `resource_exhausted` | no | `retry_same_identity` | no | source |
| `signal_send_conflict` | `signal.send` status 409, object `data` with `code: conflict` and the original receipt | 409 `already_exists` | no | `reconcile` | no | source |
| `signal_send_expired` | `signal.send` status 410, object `data` with `code: expired` | 400 `failed_precondition` | no | `correct_request` | no | source |
| `signal_send_workflow_finished` | `signal.send` status 409, object `data` with `code: workflow_finished` | 409 `already_exists` | no | `reconcile` | no | source |
| `signal_send_generation_closed` | `signal.send` status 409, object `data` with `code: generation_closed` and `activeGeneration` | 409 `already_exists` | no | `correct_request` | no | source |
| `signal_bind_conflict` | `signal.bind` status 409, object `data` with `code: conflict` and the bound `taskId` | 409 `already_exists` | no | `reconcile` | no | source |
| `signal_bind_generation_closed` | `signal.bind` status 409, object `data` with `code: generation_closed` and `activeGeneration` | 409 `already_exists` | no | `correct_request` | no | source |
| `signal_bind_workflow_finished` | `signal.bind` status 409, object `data` with `code: workflow_finished` | 409 `already_exists` | no | `reconcile` | no | source |
| `signal_receipt_missing` | `signal.receipt` status 404, string `data` | 404 `not_found` | no | `reconcile` | no | source |
| `cancel_request_not_found` | `cancel.request` status 404, object `data` with `code: not_found` | 404 `not_found` | no | `reconcile` | no | source |
| `cancel_get_not_found` | `cancel.get` status 404, object `data` with `code: not_found` | 404 `not_found` | no | `reconcile` | no | source |
| `cancel_ack_not_found` | `cancel.ack` status 404, object `data` with `code: not_found` | 404 `not_found` | no | `reconcile` | no | source |
| `cancel_reconcile_not_found` | `cancel.reconcile` status 404, object `data` with `code: not_found` | 404 `not_found` | no | `reconcile` | no | source |
| `cancel_request_intent_conflict` | `cancel.request` status 409, object `data` with `code: cancel_id_conflict` and the first record | 409 `already_exists` | no | `reconcile` | no | source |
| `cancel_request_unsupported_reason_version` | `cancel.request` status 400, object `data` with `code: unsupported_reason_version` | 400 `invalid_argument` | no | `correct_request` | no | source |
| `cancel_ack_not_acquired` | `cancel.ack` status 409, object `data` with `code: not_acquired` | 409 `already_exists` | no | `reconcile` | no | source |
| `cancel_ack_lease_holder_mismatch` | `cancel.ack` status 409, object `data` with `code: lease_holder_mismatch` | 409 `already_exists` | no | `reconcile` | no | source |
| `cancel_ack_conflict` | `cancel.ack` status 409, object `data` with `code: ack_conflict` | 409 `already_exists` | no | `reconcile` | no | source |
| `cancel_reconcile_conflict` | `cancel.reconcile` status 409, object `data` with `code: reconcile_conflict` | 409 `already_exists` | no | `reconcile` | no | source |
| `cancel_parent_canceled_promise_create` | `promise.create` status 409, object `data` with `code: parent_canceled` | 409 `already_exists` | no | `reconcile` | no | source |
| `cancel_parent_canceled_task_create` | `task.create` status 409, object `data` with `code: parent_canceled` | 409 `already_exists` | no | `reconcile` | no | source |
| `compensation_begin_not_found` | `compensation.begin` status 404, object `data` with `code: not_found` | 404 `not_found` | no | `reconcile` | no | source |
| `compensation_get_not_found` | `compensation.get` status 404, object `data` with `code: not_found` | 404 `not_found` | no | `reconcile` | no | source |
| `compensation_action_not_found` | `compensation.action_report` status 404, object `data` with `code: compensation_action_not_found` | 404 `not_found` | no | `reconcile` | no | source |
| `compensation_begin_unsupported_version` | `compensation.begin` status 400, object `data` with `code: unsupported_compensation_version` | 400 `invalid_argument` | no | `correct_request` | no | source |
| `compensation_begin_invalid_plan` | `compensation.begin` status 400, object `data` with `code: invalid_compensation_plan` | 400 `invalid_argument` | no | `correct_request` | no | source |
| `compensation_begin_plan_conflict` | `compensation.begin` status 409, object `data` with `code: compensation_plan_conflict` and the first record | 409 `already_exists` | no | `reconcile` | no | source |
| `compensation_begin_run_not_pending` | `compensation.begin` status 409, object `data` with `code: run_not_pending` | 409 `already_exists` | no | `reconcile` | no | source |
| `compensation_action_lease_mismatch` | `compensation.action_report` status 409, object `data` with `code: lease_holder_mismatch` | 409 `already_exists` | no | `reconcile` | no | source |
| `compensation_action_conflict` | `compensation.action_report` status 409, object `data` with `code: compensation_action_outcome_conflict` and the retained record. Returned for a different outcome while the record is live | 409 `already_exists` | no | `reconcile` | no | source |
| `compensation_action_closed` | `compensation.action_report` status 409, object `data` with `code: compensation_closed` and the retained record. Returned for a new or different outcome on a terminal or interrupted record | 409 `already_exists` | no | `reconcile` | no | source |
| `compensation_root_settlement_open` | `task.fulfill`, `promise.settle`, or a `task.fence` nested `promise.settle` status 409, object `data` with `code: compensation_open` and the current record | 409 `already_exists` | no | `reconcile` | no | source |
| `compensation_intervention_conflict` | `compensation.intervention_open` status 409, object `data` with `code: intervention_conflict` and the retained record | 409 `already_exists` | no | `reconcile` | no | source |
| `compensation_invalid_resolution` | `compensation.resolve` status 400, object `data` with `code: invalid_resolution`. Returned for `actionOutcome: "unknown"` in every phase, and for a resolution outside `allowedResolutions`; terminal `mark_completed` and `mark_failed` acknowledgments bypass only the allowed-list check | 400 `invalid_argument` | no | `correct_request` | no | source |
| `compensation_resolution_conflict` | `compensation.resolve` status 409, object `data` with `code: resolution_conflict` and the retained record. Returned for a non-replay resolution against an already-resolved intervention and for a terminal acknowledgment that contradicts the action outcome | 409 `already_exists` | no | `reconcile` | no | source |
| `compensation_resolve_closed` | `compensation.resolve` status 409, object `data` with `code: compensation_closed` and the retained record. Returned for non-replay resolutions on `completed` and `interrupted` records, for a non-replay `retry` on terminal `compensation_failed`, and for a terminal `compensation_failed` resolution of an unsettled action without an `actionOutcome`. Exact replays of retained resolutions return 200 first | 409 `already_exists` | no | `reconcile` | no | source |

`park` means stop this item and keep the worker alive. `reconcile` means read
the durable state before deciding. `correct_request` means change the request.
`retry_same_identity` means repeat the same request identity, not issue a new
logical operation. `stop` is available for an application-level fatal decision;
none of these error rows requires it.

### SDK error types today

These are the concrete types or tuples raised by the current SDK source. They
are observations of the SDKs, not an endorsement of the mapping.

No SDK has a cancel API yet. Raw callers use the NATS envelope kinds or the
Connect `CancelService`; the generic transport error types below carry the
same status. The engine code is in `data.code` on NATS and in the Connect
error message on HTTP.

| Condition id | TypeScript | Python | Rust | Elixir |
| --- | --- | --- | --- | --- |
| malformed request or envelope | `Error` with `response.head.status`; `NetworkError` if the body cannot be parsed | `ServerError`; `MalformedReplyError` for an unparseable body | `ClientError::ServerError`; `ClientError::MalformedReply` for an unparseable body | `{:error, {status, kind, data}}`; `{:error, {:malformed_reply, reason}}`; `DurableNats.RequestError` through `Context.refused!` |
| quota or limit | `Error` with status 400 | `ServerError(status=400, ...)` | `ClientError::ServerError { code: 400, .. }` | `{:error, {400, kind, data}}` or `DurableNats.RequestError` |
| NATS no responder | `NetworkError` | `MalformedReplyError` | `ClientError::MalformedReply` | `{:error, {503, kind, description}}` |
| HTTP connection refused | `NetworkError` | `httpx.ConnectError` | `ClientError::NetworkError` | `{:error, %Req.TransportError{reason: :econnrefused}}` |
| HTTP 503 | `Error` with status 503 | `ServerError(status=503, ...)` | `ClientError::ServerError { code: 503, .. }` | `{:error, {503, kind, data}}` |
| missing promise or task | `Error` with status 404, tested with `isNotFound` | `ServerError(status=404, ...)` | `ClientError::ServerError { code: 404, .. }` | `{:error, {404, kind, data}}` |
| lease conflict on fulfill | `LeaseLostError` | `ServerError(status=409, ...)`, logged by `Worker._fulfill` | `ClientError::LeaseLost(TaskLease)` | `{:error, {409, kind, data}}`, logged by `Worker.fulfill_value` |
| lease conflict on suspend | `LeaseLostError` | `SuspendRefusedError` | `ClientError::LeaseLost(TaskLease)` | `DurableNats.LeaseLostError` |
| lease conflict on heartbeat | no error, the 200 is accepted | no error, the 200 is accepted | `Ok(())` | `{:ok, response}` |
| corrupt stored value | `ValueDecodeError` in worker/replay; raw `SyntaxError` in some client result paths | `json.JSONDecodeError` or `binascii.Error`; no dedicated type | `ClientError::CodecError` or `ClientError::Base64Error` | `Jason.DecodeError` or `ArgumentError`; no dedicated type |
| unknown future reply | `Error` with status 418 on NATS; unknown HTTP code becomes status 500 | `ServerError(status=418, ...)` on NATS; `ServerError(status=500, ...)` on HTTP | `ClientError::ServerError { code: 418, .. }` on NATS; `ClientError::ServerError { code: 500, .. }` on HTTP | `{:error, {418, kind, data}}` on NATS; `{:error, {500, kind, data}}` on HTTP |
| local wait timeout | `NetworkError` | `TimeoutError` | `ClientError::AwaitTimeout` on NATS; `ClientError::RequestTimeout { millis }` on HTTP | `{:error, :timeout}` on NATS; `{:error, {:request_timeout, timeout_ms, kind}}` on HTTP |

## Unrecognized replies

A reply code or status that this SDK revision does not recognize never
authorizes another irreversible effect. The action is `reconcile` or `park`,
never a blind retry of a non-idempotent operation. Set
`irreversible_effect_authorized` to false for every unknown or ambiguous row.
[`check_fixture.py`](../conformance/errors/check_fixture.py) enforces that rule
without an engine.

The synthetic 418 and `future_code` values are intentional. They are not an
engine contract; they model a future reply. Every SDK currently maps an
unknown HTTP Connect code to 500, which hides the unknown status and makes it
look like an infrastructure failure. That is a defect against this rule and is
listed below.

## Interactive caller versus worker recovery

An interactive caller can show a malformed-request error to the user, fix the
input, and submit a new request. For a timeout or unknown reply it should read
the promise, task, or schedule first. A read-only operation can be retried;
a mutation must use its durable identity and the evidence described in
[mutation outcomes](mutation-outcomes.md).

A worker recovering a task has a fencing token: the task id and version. It
must not fulfill or release after a lease conflict. Heartbeat is not a
liveness proof because the engine returns 200 while skipping stale items.
After a timeout or unknown reply the worker must reconcile the task and its
journal before deciding. A corrupt item should be parked without taking down
the worker. For non-idempotent effects, the worker's journal or in-flight
marker is the evidence; the error response is not permission to repeat the
effect.

## What the SDKs do today

These are findings for later work. No SDK was changed as part of this table.

- `sdks/ts/src/network.ts` and `sdks/ts/src/connectNetwork.ts` throw a plain
  `Error` with a `response` property for every engine 4xx, including malformed
  input and quota refusal. There is no malformed-input or payload-limit type.
- `sdks/python/src/durable_nats_sdk/network.py` and `connect_network.py` use
  `ServerError` for malformed input, quota refusal, 404, 409, and 503. There
  is no distinct malformed-input, quota, not-found, or lease-conflict type.
- `sdks/rust/durable-nats-sdk/src/error.rs` uses
  `ClientError::ServerError { code, message }` for malformed input, quota,
  404, and unknown statuses. `ClientError::NotFound { id }` exists but is
  constructed by replay code in `replay.rs`, not by the transport for a 404.
- `sdks/elixir/durable_nats_sdk/lib/durable_nats/context.ex` turns a 4xx into
  `DurableNats.RequestError` through `refused!`. There is no distinct
  malformed-input, quota, or not-found exception. Malformed and quota replies
  are both status 400, so callers must inspect the message.
- NATS no-responder handling is inconsistent. TypeScript
  `NatsNetwork.send` checks the 503 status header and raises `NetworkError`.
  Elixir `NatsTransport.await_reply/3` handles the status frame and returns
  `{:error, {503, kind, description}}`. Python `NatsNetwork.send` and Rust
  `NatsNetwork.send` parse the empty payload as an envelope and produce
  `MalformedReplyError` and `ClientError::MalformedReply` respectively. All
  four classify the result as infrastructure, but two lose the no-responder
  meaning.
- Lease conflict on fulfill is not a lease type in Python or Elixir. Python
  `Worker._fulfill` in `sdks/python/src/durable_nats_sdk/worker.py` logs
  `ServerError` 409, forgets the failed-attempt count, and returns false.
  Elixir `Client.lease_lost?/1` in
  `sdks/elixir/durable_nats_sdk/lib/durable_nats/client.ex` recognizes only
  `task.fence` and `task.suspend`, so `Worker.fulfill_value` logs a raw
  `{:error, {409, kind, data}}` instead of raising
  `DurableNats.LeaseLostError`.
- When `task.acquire` returns 409 with `data.reason` set to
  `version_mismatch`, leave the offer pending. A worker that serves the
  recorded function version can acquire the same offer. Rust exposes the
  reason in `ClientError::ServerReply`. Connect clients recover it from the
  exact `task.acquire failed: version_mismatch: ` prefix.
- For a 409 without that evidence, reconcile ownership with `task.get` before
  acting. A reference to a version mismatch elsewhere in the message gives
  no assurance that the task is still available.
- Heartbeat cannot report a lease conflict in any SDK because the engine
  returns 200 for stale, wrong-pid, missing, and non-live items. TypeScript
  `Worker.sendHeartbeat`, Python `_heartbeat_loop`, Rust `task_heartbeat`, and
  Elixir `Worker.send_heartbeat` all treat the 200 as success. Reconciliation
  requires `task.get`.
- Corrupt payload handling disagrees with `park`. TypeScript
  `Worker.runWithInflightMarker` and the client coroutine path catch
  `ValueDecodeError` and fulfill the task as rejected with
  `decodeFailureValue`. Python `Worker._execute_task` catches the decode
  failure and calls `_fulfill_reject` with `failed to decode param`. Rust
  `worker.rs` catches `task_args` errors and calls `task_fulfill` with
  `rejected`. Elixir `Worker.run_function` uses `Codec.decode_args_safe` and
  calls `fulfill_reject`. All four perform an irreversible settlement that the
  error table does not authorize.
- Unknown HTTP Connect codes collapse to 500 in TypeScript
  `responseStatus`, Python `_CONNECT_ERROR_CODE_TO_STATUS` fallback, Rust
  `connect_error_code_to_status`, and Elixir `ConnectTransport`.
  `isInfrastructureError`, `is_infrastructure_error`, `is_infrastructure`, and
  `Client.infrastructure_error?/1` then report an infrastructure failure. That
  can release or retry a mutation instead of forcing reconciliation.
- Local timeout handling is not uniform. TypeScript uses `NetworkError` for
  both transports, Python uses `TimeoutError` for both, Rust distinguishes
  `AwaitTimeout` from `RequestTimeout`, and Elixir distinguishes `:timeout`
  from `{:request_timeout, timeout_ms, kind}`. Worker paths classify these as
  infrastructure and release the task; that is lease recovery, not
  authorization to repeat an external effect.
- A 503 is not always equivalent. The engine's own `CasExhausted` path maps
  to `unavailable`, and Rust `task_fulfill` retries it up to five times with
  the comment that nothing was persisted. A 503 from an intermediary has no
  such guarantee and must be reconciled for a mutation.

## Contract edges that are not conflicts

The table must not be read as overriding the existing reconciliation model:

- `promise.create`, `promise.settle`, and `schedule.create` return 200 with the
  retained record when the same identity arrives with different intent. The
  caller compares the record; there is no 409. A status-only retry is
  ambiguous.
- `task.heartbeat` returns 200 whether every item renewed, some were skipped,
  or all were skipped. The response is not evidence of renewal.
- `task.suspend` status 300 is a successful preload response, not an error.
- `schedule.delete` leaves no tombstone. A 404 shows absence, not which caller
  removed the schedule.
- The Connect mapping for 400, 404, 409, 422, 403, and 501 is
  `invalid_argument`, `not_found`, `already_exists`, `failed_precondition`,
  `permission_denied`, and `unimplemented`. Other engine statuses become
  `internal`.
- NATS no-responder status requires the protocol reply subject. If a
  JetStream stream still exists but no engine is consuming, a publish can be
  accepted and the caller can wait instead of receiving 503.

## Reproduce

The harness starts disposable NATS containers, starts the engine binary passed
with `--engine`, sends raw NATS envelopes and raw Connect JSON requests, writes
`observed.json`, and removes its containers. It does not use an SDK's response
mapping. Python dependencies come from the Python SDK's locked environment.

```sh
# Check the fixture without an engine.
mise exec -- python3 conformance/errors/check_fixture.py

# Build in a temporary local clone, then observe and compare.
tmp=$(mktemp -d)
git clone --local --no-hardlinks . "$tmp/repo"
(cd "$tmp/repo" && mise exec -- cargo build --locked --bin durable-nats)
(cd "$tmp/repo/sdks/python" && mise exec -- uv run --frozen --extra dev \
  python ../../conformance/errors/run_errors.py \
  --engine "$tmp/repo/target/debug/durable-nats" --strict)
rm -rf "$tmp"
```

`--strict` exits non-zero when an observed status, code, body shape, or
no-responder result differs from `decisions.json`, or when an observable entry
lacks a required transport observation. For version admission, the harness
checks the NATS reason and the Connect message prefix. It then verifies that a
compatible worker can acquire the original offer. The harness fails if a setup
request or a condition it must provoke does not behave as expected.

## What was not observed

- The unknown 418 and `future_code` replies are synthetic and source-derived.
  No running engine emits them.
- Local timeout error objects are produced inside each SDK. The harness cannot
  observe them through a raw wire client, so the timeout row is `sdk_local`
  and its type names come from SDK source.
- HTTP 503 `unavailable` from `CasExhausted` is source-derived. The harness did
  not force the engine's CAS retry budget to exhaust. Connection refusal was
  observed on the engine's HTTP listener after shutdown.
- SDK codec exceptions were read from source. The wire observations prove that
  both transports return the corrupt bytes with 200, not that every SDK raises
  the same class on every code path.
- Interactive caller and worker recovery behavior is source-derived. No SDK
  was executed to confirm worker policy after each error.
- Authentication failures, authorization policies, 429 rate limits, and
  intermediary-generated 5xx responses are outside this fixture.
