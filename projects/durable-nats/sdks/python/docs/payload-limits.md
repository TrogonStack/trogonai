# Payload limits

The engine limits are measured in
[docs/payload-limits.md](../../../docs/payload-limits.md). This page describes
what the Python SDK raises for each limit, which requests are sent, and what a
worker settles when a result is too large.

## The typed error

`PayloadTooLargeError` is importable from `durable_nats_sdk` and from
`durable_nats_sdk.errors`. Its stable code is `payload_too_large`.

```python
from durable_nats_sdk import PayloadTooLargeError

try:
    await client.promises.create(id, param=large_param)
except PayloadTooLargeError as error:
    error.code          # "payload_too_large"
    error.operation     # "promise.create"
    error.size          # observed bytes, or None when the HTTP library refused
    error.limit         # bytes
    error.limit_kind    # "transport" or "state"
```

`size` is the encoded request size for a client-side transport refusal, the
resulting state size for an engine state refusal, and `None` for an HTTP 429
body-limit reply because the HTTP library rejects the body before the service
can measure it. The error's text and data never contain the rejected value.

The error is a `ServerError` with status 400 for state refusals and NATS
transport refusals, and status 429 for HTTP transport refusals. It is not an
infrastructure error and is never retried by the SDK.

## Cases

| Case | What the caller sees | Request sent | State changed |
| --- | --- | --- | --- |
| NATS request bytes exceed the connected broker's advertised `max_payload` | `PayloadTooLargeError`, `limit_kind="transport"`, size is the encoded request, limit is the advertised value | No | No |
| HTTP request body exceeds the configured `body_limit`, default 4,194,304 bytes | `PayloadTooLargeError`, `limit_kind="transport"`, size is the encoded body, limit is the configured value | No | No |
| HTTP 429 `resource_exhausted` with `request body size exceeds limit N` | `PayloadTooLargeError`, `limit_kind="transport"`, size is `None`, limit is `N` | Yes | No |
| Engine state refusal over NATS, Connect, or the local runtime | `PayloadTooLargeError`, `limit_kind="state"`, size is the resulting state, limit is the state budget | Yes | No |
| Worker result or failure exceeds a limit | The run is rejected with a small failure value carrying `code`, `operation`, `size`, `limit`, and `limitKind`; the caller sees a rejected promise | Yes | The rejection is the settlement |
| Any other 400 or 429 reply | The existing `ServerError` or `UnknownReplyError` behavior | Yes | Depends on the engine reply |

A NATS request at exactly `max_payload` encoded bytes is sent. The check uses
the live connection's advertised `max_payload`; there is no built-in constant.
The client library compares payload bytes before it serializes headers, so a
payload at the ceiling can still exceed the broker's wire limit once the
subject and headers are included.

## What to do with a larger value

Use an external object store, database, or application-owned blob store and
pass a reference, size, and digest in the value. Keep the inline reference
small. For failures, store the full error or stack externally and settle with
a short message plus the reference. The engine guide's "What to do with a
larger value today" section has the same recommendation and the measured
boundaries.

Do not retry a `PayloadTooLargeError` unchanged. Reduce the value or store it
externally. The SDK does not retry this error through its infrastructure
recovery path.

## Worker settlement

A worker whose result or failure is too large settles the task as rejected
with a bounded failure value:

```json
{
  "code": "payload_too_large",
  "message": "task.fulfill exceeded the state payload limit",
  "operation": "task.fulfill",
  "size": 32800,
  "limit": 32512,
  "limitKind": "state"
}
```

The value also carries the header `workflow:error` equal to
`payload_too_large`. The rejected value never includes the function result or
the exception text. If the small rejection itself cannot be stored, the worker
stops that settlement attempt instead of sending the large value again.

## Rules and tests

| Rule | Test |
| --- | --- |
| The public error exposes the stable code, operation, size, limit, limit kind, and is not retryable | `test_payload_too_large_error_is_public_and_not_retryable` |
| A transport refusal does not echo the payload | `test_payload_too_large_error_does_not_echo_payload` |
| A NATS request exactly at the advertised `max_payload` is sent | `test_nats_pre_send_allows_request_exactly_at_max_payload` |
| A NATS request one byte over the advertised `max_payload` is refused without publishing | `test_nats_pre_send_rejects_request_one_byte_over_max_payload` |
| The NATS limit comes from the connected server, not a constant | `test_nats_pre_send_uses_connected_server_max_payload` |
| The NATS state refusal maps to the typed error | `test_nats_state_refusal_maps_to_typed_error` |
| Another NATS 400 keeps its existing `ServerError` mapping | `test_nats_other_400_keeps_server_error` |
| The Connect body limit defaults to 4,194,304 bytes | `test_connect_body_limit_defaults_to_engine_limit` |
| The Connect body limit is configurable and validated | `test_connect_body_limit_is_an_option` |
| An HTTP body exactly at the configured limit is sent | `test_connect_pre_send_allows_body_exactly_at_limit` |
| An HTTP body one byte over the configured limit is refused without a POST | `test_connect_pre_send_rejects_body_one_byte_over_limit` |
| The HTTP 429 body-limit reply maps to the typed error with unknown size | `test_connect_429_body_limit_maps_to_typed_error` |
| Another HTTP 429 `resource_exhausted` reply keeps its existing `UnknownReplyError` mapping | `test_connect_other_resource_exhausted_keeps_unknown_reply` |
| The Connect state refusal maps to the typed error | `test_connect_state_refusal_maps_to_typed_error` |
| Another Connect `invalid_argument` keeps its existing `ServerError` mapping | `test_connect_other_invalid_argument_keeps_server_error` |
| The local state refusal raises the same typed error and leaves state unchanged | `test_local_state_limit_raises_typed_error` |
| A local 400 that is not the state refusal keeps its existing mapping | `test_local_other_400_keeps_server_error` |
| A worker result over the local state budget settles a small rejection without retry | `test_worker_result_over_state_limit_settles_small_rejection` |
| A worker result over the transport limit settles a small rejection without retry | `test_worker_result_over_transport_limit_settles_small_rejection` |
| A worker failure reason over the limit settles a small rejection without retry | `test_worker_failure_over_limit_settles_small_rejection` |
| A function that raises the typed error is not retried | `test_worker_function_payload_error_is_not_retried` |
| A minimal rejection that is also refused stops without another settlement attempt | `test_worker_minimal_rejection_failure_stops_without_retry` |

The live checks use a disposable broker with `max_payload` 32,768 and the real
engine:

| Rule | Test |
| --- | --- |
| An oversized NATS start fails immediately with no state change | `test_nats_oversized_start_raises_typed_error_without_waiting` |
| An oversized Connect start fails immediately with no state change | `test_connect_oversized_start_raises_typed_error_without_waiting` |
| A NATS value that fits the transport but exceeds the state budget is typed | `test_nats_state_budget_refusal_is_typed` |
| A Connect value that fits the transport but exceeds the state budget is typed | `test_connect_state_budget_refusal_is_typed` |
| A worker result over the transport limit ends rejected rather than hanging | `test_worker_result_over_transport_limit_is_rejected` |
| A worker result over the state budget ends rejected rather than hanging | `test_worker_result_over_state_budget_is_rejected` |
