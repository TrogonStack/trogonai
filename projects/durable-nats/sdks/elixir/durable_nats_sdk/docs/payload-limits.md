# Payload limits

A value can be too large for the broker, for the Connect HTTP body, or for the
engine's state budget. The SDK reports all three as
`DurableNats.PayloadTooLargeError` with a stable `code` of
`"payload_too_large"`, the `operation`, the observed `size` in bytes when it is
known, the `limit` in bytes, and `kind` set to `:transport` or `:state`. The
error never contains the payload.

The engine measurements, boundary definitions, and the supported alternative
are in [the root payload-limits guide](../../../../docs/payload-limits.md).

## Cases and required behavior

| Case | What the caller sees | What to do | Test |
| --- | --- | --- | --- |
| NATS request larger than the connected broker's advertised `max_payload` | `{:error, %DurableNats.PayloadTooLargeError{kind: :transport}}` with the exact encoded size, including NATS headers. Nothing is subscribed or published. | Store the value externally and pass a reference, size, and digest. | `NATS pre-send check refuses one byte over without subscribing or publishing` |
| NATS request exactly at `max_payload` | The request is sent. | Leave headroom for identifiers, tags, headers, and other values. | `NATS pre-send check reads the connection limit and sends at the exact limit` |
| Connect body larger than `http_body_limit` | `{:error, %DurableNats.PayloadTooLargeError{kind: :transport}}` with the exact encoded body size. No HTTP request is sent. | Store the value externally and pass a reference, size, and digest. | `Connect pre-send check refuses one byte over without sending a request` |
| Connect body exactly at `http_body_limit` | The request is sent. | Leave headroom for envelope fields. | `Connect pre-send check sends at the exact body limit` |
| Connect HTTP 429 `resource_exhausted` body-limit reply | `{:error, %DurableNats.PayloadTooLargeError{kind: :transport}}` with the limit from the reply and `size` set to `nil`. | Store the value externally. A server configured lower than the client limit is still typed. | `Connect body-limit 429 maps to a typed transport error` |
| Connect reply with the body-limit message but a different status, code, or message | The existing reply mapping, not `PayloadTooLargeError`. | Inspect the existing error shape. | `Connect body-limit mapping requires the 429 status`; `Connect body-limit mapping requires the resource_exhausted code`; `Connect body-limit mapping requires the documented message` |
| Engine state refusal over NATS | `{:error, %DurableNats.PayloadTooLargeError{kind: :state}}` with the state size and limit from the reply. | Store the value externally and pass a reference, size, and digest. | `NATS state refusal maps to a typed state error` |
| Engine state refusal over Connect | `{:error, %DurableNats.PayloadTooLargeError{kind: :state}}` with the state size and limit from the reply. | Store the value externally and pass a reference, size, and digest. | `Connect state refusal maps to a typed state error` |
| State refusal from the in-process runtime | The same `PayloadTooLargeError` as the live transports, and the local state is unchanged. | Use the same handling for local and live tests. | `local state refusal matches the live typed error`; `local runtime returns the typed error directly` |
| A 400 with a different message | The existing `{400, kind, data}` or `RequestError` behavior. | Fix the request; do not treat it as a size limit. | `Connect non-state 400 keeps its existing mapping` |
| A state-limit message with a different status | The existing status tuple, not `PayloadTooLargeError`. | Inspect the existing error shape. | `state refusal mapping requires the 400 status`; `Connect state refusal mapping requires the HTTP 400 status` |
| Worker function result too large | The run is rejected with a small value carrying `"code" => "payload_too_large"`, the size, and the limit. The original result is not stored. | Read the rejection from the run and move the result to external storage. | `worker settles an oversized result as a small payload_too_large rejection` |
| Worker failure value too large | The run is rejected with the same small `payload_too_large` value instead of retrying or waiting for redelivery. | Read the rejection from the run and store the full failure externally next time. | `worker settles an oversized failure as a small payload_too_large rejection` |
| A request refused for size inside workflow code | `Context.run/3` returns `{:error, %DurableNats.PayloadTooLargeError{}}`; the worker does not charge the application retry policy. | Handle the typed error and pass a reference instead. | `Context.run returns the typed error for an oversized child input`; `worker does not retry a payload-too-large request failure` |
| Retry and transport classification | `Client.infrastructure_error?/1` is false, `Client.unrecognized_reply?/1` is false, and the request transport stays healthy. | Do not retry the same payload. Change the value or store it externally. | `payload too large error is not retryable and keeps the request transport healthy` |
| Error shape | `code`, `operation`, `size`, `limit`, and `kind` are available, and `Exception.message/1` contains none of the payload. | Use the fields for telemetry; keep the value out of logs. | `payload too large error exposes a stable code and never echoes the payload` |
