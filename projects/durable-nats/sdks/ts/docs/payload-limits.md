# Payload limits

The engine-side measurements and broker configurations are in
[Request payload limits](../../../docs/payload-limits.md).

## Caller contract

| Case | What the caller sees | What to do | Tests |
| --- | --- | --- | --- |
| A NATS request would exceed the connected server's advertised `max_payload` | `PayloadTooLargeError` with `kind: "transport"`, the operation, the encoded size including NATS headers, and the live limit. Nothing is published and no reply subscription is created. | Store the value externally and pass a reference, size and digest. Do not retry the same inline value. | `refuses one byte over the advertised max_payload without publishing or subscribing`, `allows a request exactly at the advertised max_payload`, `reads the limit from the live connection`, `refuses an oversized NATS start immediately and leaves no state` |
| A Connect request body would exceed `httpBodyLimitBytes` | `PayloadTooLargeError` with `kind: "transport"`, the operation, the encoded body size, and the configured limit. The HTTP request is not sent. The option defaults to 4,194,304 bytes. | Raise the option only when the server is configured higher, or use an external reference, size and digest. | `defaults to the engine's 4 MiB body limit`, `allows a body exactly at the configured limit`, `refuses one byte over the configured limit without calling fetch`, `checks the Connect body before sending and maps the engine 429 body refusal` |
| The HTTP library rejects the body with 429 `resource_exhausted` | `PayloadTooLargeError` with `kind: "transport"`, the operation, the sent body size, and the limit parsed from the reply. Other `resource_exhausted` replies keep their existing mapping. | Use an external reference, size and digest. Do not retry the same body. | `maps a 429 resource_exhausted body-limit reply`, `leaves other resource_exhausted replies on their current mapping`, `checks the Connect body before sending and maps the engine 429 body refusal` |
| The engine rejects a mutation whose resulting state exceeds its budget | `PayloadTooLargeError` with `kind: "state"`, the operation, the observed state size, and the state limit. Other 400 replies keep their existing mapping. | Use an external reference, size and digest. Retrying the same mutation does not help. | `maps the engine state refusal`, `keeps other 400 replies on their current mapping`, `maps the Connect state refusal`, `keeps other invalid_argument replies on their current mapping`, `maps a value that fits NATS transport but exceeds the state budget`, `maps a Connect state refusal` |
| `LocalNetwork` rejects the same state growth | The same `PayloadTooLargeError` with status 400 and `kind: "state"`, with no partial state. A local run whose result is too large ends rejected. | Use the same external-reference shape as the live engine. | `raises the same typed state error`, `ends a local run rejected when its result is too large` |
| A worker result or failure would exceed a transport or state limit | The run is settled once as rejected with a compact `payload_too_large` failure carrying the operation, size, limit and kind. `Handle.result()` rejects with `PayloadTooLargeError` and the handler is not run again. The value is not stored. | Read the typed error, then move the result or failure to external storage and pass a reference, size and digest. | `settles an oversized result once as a compact rejection`, `settles an oversized failure once as a compact rejection`, `ends a worker run rejected when its result exceeds the transport limit`, `ends a worker run rejected when its result exceeds the state budget` |

## Error shape and retry rule

`PayloadTooLargeError` has `code: "payload_too_large"`, `operation`, `size`
when known, `limit`, `kind: "transport" | "state"`, and `retryable: false`.
Its message never contains the value. It is not an infrastructure error and is
not retried.

The shape and retry rule are pinned by `carries the stable code, operation,
size, limit, and limit kind`, `does not include the payload in its message`,
`round-trips the compact worker settlement without retaining the value`, and
`does not retry a payload-too-large handler failure`.

## Owner decision

If an origin's retained state leaves no room for the compact rejection, the
worker cannot settle that task. The SDK stops retrying that delivery instead
of looping. An owner must decide whether such an origin is repaired by raising
the broker budget or by operator cleanup.
