# Payload limits

The engine measurements and broker configurations are in
[docs/payload-limits.md](../../../../docs/payload-limits.md). This page describes
what the Rust SDK returns for each limit, which requests are sent, and what a
worker settles when a result is too large.

## The typed error

`ClientError::PayloadTooLarge` is re-exported through `ClientError` at the
crate root. Its stable code is `PAYLOAD_TOO_LARGE_CODE`, equal to
`"payload_too_large"`.

```rust
use durable_nats_sdk::error::{ClientError, PayloadLimitKind};

match client.promises().create(options).await {
    Err(ClientError::PayloadTooLarge {
        operation,
        observed,
        limit,
        kind,
        status,
    }) => {
        // operation: "promise.create"
        // observed: encoded request or resulting-state bytes, when known
        // limit: the byte ceiling
        // kind: PayloadLimitKind::Transport or PayloadLimitKind::State
        // status: 400 for NATS/state, 429 for HTTP transport refusals
    }
    Err(other) => return Err(other),
    Ok(_) => {}
}
```

`is_payload_too_large()` identifies the variant. `payload_limit_kind()` returns
`Some(PayloadLimitKind)`. The error is not infrastructure, is never retried by
the SDK, and its text never contains the rejected value.

`observed` is the encoded request size for a client-side transport refusal,
the resulting state size for an engine state refusal, and `None` for an HTTP
429 body-limit reply because the HTTP library rejects the body before the
service can measure it. NATS sizes include the serialized HPUB header block,
so they are the broker-visible request size, not only the JSON body.

## Cases

| Case | What the caller sees | Request sent | State changed |
| --- | --- | --- | --- |
| NATS request bytes exceed the connected broker's advertised `max_payload` | `PayloadTooLarge`, `kind = Transport`, observed is the encoded request including headers, limit is the advertised value | No | No |
| HTTP request body exceeds the configured `http_body_limit`, default 4,194,304 bytes | `PayloadTooLarge`, `kind = Transport`, observed is the encoded body, limit is the configured value, status 429 | No | No |
| HTTP 429 `resource_exhausted` with `request body size exceeds limit N` | `PayloadTooLarge`, `kind = Transport`, observed is `None`, limit is `N`, status 429 | Yes | No |
| Engine state refusal over NATS, Connect, or the local runtime | `PayloadTooLarge`, `kind = State`, observed is the resulting state, limit is the state budget, status 400 | Yes | No |
| Worker result or failure exceeds a limit | The run is rejected with a compact failure carrying `code`, `operation`, `size`, `limit`, and `limitKind`; the caller sees a typed rejection | Yes | The rejection is the settlement |
| Any other 400 or 429 reply | The existing `ServerError`, `ServerReply`, or `MalformedReply` behavior | Yes | Depends on the engine reply |

A NATS request at exactly `max_payload` encoded bytes is sent. The check uses
the live connection's advertised `max_payload`; there is no built-in
constant. A value at the ceiling can still exceed the broker's wire limit in
a client that does not count headers; this SDK includes them.

## What to do with a larger value

Use an external object store, database, or application-owned blob store and
pass a reference, size, and digest in the value. Keep the inline reference
small. For failures, store the full error or stack externally and settle with
a short message plus the reference. The engine guide's "What to do with a
larger value today" section has the measured boundaries.

Do not retry a `PayloadTooLarge` unchanged. Reduce the value or store it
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

The value also carries `workflow:error` equal to `payload_too_large`, plus
`workflow:payload_operation`, `workflow:payload_size` when known,
`workflow:payload_limit`, and `workflow:payload_kind`. The rejected value
never includes the function result or the exception text. If the compact
rejection itself cannot be stored, the worker stops that settlement attempt
instead of sending the large value again. `Handle::await_result()`
reconstructs `ClientError::PayloadTooLarge` from the compact headers.

## Rules and tests

| Rule | Test |
| --- | --- |
| The public error exposes the stable code, operation, observed size, limit, kind, and is not retryable | `payload_too_large_error_is_public_and_not_retryable` |
| The error and compact settlement do not echo the rejected value | `payload_too_large_error_does_not_echo_the_payload` |
| The NATS size equals the HPUB total length and a request exactly at the limit is sent | `nats_request_size_matches_the_hpub_total_length` |
| A NATS request one byte over is refused without subscribing or publishing | `nats_pre_send_refusal_does_not_subscribe_or_publish` |
| The NATS limit comes from the connected server | `nats_pre_send_uses_the_connected_server_max_payload` |
| The Connect body limit defaults to 4,194,304 bytes | `connect_body_limit_defaults_to_the_engine_limit` |
| The Connect body limit is configurable | `connect_body_limit_is_an_option` |
| An HTTP body exactly at the configured limit is sent | `connect_pre_send_allows_a_body_exactly_at_the_limit` |
| An HTTP body one byte over is refused without a POST | `connect_pre_send_refuses_one_byte_over_without_posting` |
| The HTTP 429 body-limit reply maps to the typed error with unknown observed size | `connect_429_body_limit_maps_to_the_typed_error` |
| Another HTTP 429 `resource_exhausted` reply keeps its existing `MalformedReply` mapping | `connect_other_resource_exhausted_keeps_its_existing_mapping` |
| A NATS state refusal maps to the typed error | `nats_state_refusal_maps_to_the_typed_error` |
| Another NATS 400 keeps its existing `ServerError` mapping | `nats_other_400_keeps_server_error` |
| A Connect state refusal maps to the typed error | `connect_state_refusal_maps_to_the_typed_error` |
| Another Connect `invalid_argument` keeps its existing `ServerError` mapping | `connect_other_invalid_argument_keeps_server_error` |
| A local state refusal is typed and leaves no partial state | `local_state_limit_returns_the_typed_error_and_leaves_no_state` |
| Another local 400 keeps its existing mapping | `local_other_400_keeps_server_error` |
| A worker result over the local state budget settles a compact rejection | `worker_result_over_the_state_limit_settles_a_small_rejection` |
| A worker result over the transport limit settles a compact rejection | `worker_result_over_the_transport_limit_settles_a_small_rejection` |
| A function that raises the typed error is not retried | `worker_function_payload_error_is_not_retried` |
| A minimal rejection that is also refused stops without another settlement attempt | `worker_minimal_rejection_failure_stops_without_retry` |
| A worker failure reason over the limit settles a compact rejection | `worker_failure_over_the_state_limit_settles_a_small_rejection` |
| The caller observes the typed error from a compact worker rejection | `caller_observes_the_typed_error_from_a_worker_rejection` |

The live checks use the real engine and a disposable broker:

| Rule | Test |
| --- | --- |
| An oversized NATS start fails immediately with no state change | `live_nats_oversized_start_is_refused_before_publish` |
| A worker result over the NATS transport limit ends rejected rather than retrying | `live_worker_oversized_result_is_settled_rejected` |

## Owner decision

If an origin's retained state leaves no room for the compact rejection, the
worker cannot settle that task. The SDK stops retrying that delivery instead
of looping. An owner must decide whether such an origin is repaired by
raising the broker budget or by operator cleanup.
