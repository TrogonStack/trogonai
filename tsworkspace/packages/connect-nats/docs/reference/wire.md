# Message encoding, metadata and errors

The wire helpers are exported from `@trogonstack/connect-nats` for custom RPC adapters.

## Payloads

| Function                                       | Result                                                                                             |
| ---------------------------------------------- | -------------------------------------------------------------------------------------------------- |
| `selectEncoding(service, requested?)`          | `'application/protobuf'` or `'application/json'` according to the service's `content_type` option. |
| `encode(schema, message, encoding, registry?)` | A `Uint8Array` containing binary protobuf or UTF-8 protobuf JSON.                                  |
| `decode(schema, bytes, encoding, registry?)`   | A typed message matching the supplied schema.                                                      |

The default is binary protobuf unless the service requires JSON.
An unsupported encoding raises `Code.InvalidArgument`.
The input schema belongs to the request and the output schema to each data reply.
A protobuf `registry` resolves `google.protobuf.Any` in JSON messages and error details.

## Metadata

`WireOptions.allowedHeaders` selects application metadata in both directions.
The default forwards none. Names match exactly, ignoring case. Values must
contain only printable ASCII characters.

The binding reserves `Content-Type`, `grpc-timeout`, `grpc-status` and names
starting with `Nats-` or `Trailer-`. Listing them cannot override the wire
format, deadline, reply status or trailer framing.

Every other valid name is eligible, including `Authorization` and `Cookie`.
For example, `allowedHeaders: ['X-Request-Id']` forwards only `x-request-id`.
Keep credentials at the authentication boundary and allow only fields that
are safe to share in both directions.

| Function                           | Result                             |
| ---------------------------------- | ---------------------------------- |
| `filterHeaders(source, options)`   | Filtered Web `Headers`.            |
| `toNatsHeaders(source, options)`   | NATS `MsgHdrs` from Web `Headers`. |
| `fromNatsHeaders(source, options)` | Web `Headers` from NATS `MsgHdrs`. |

## Native RPC replies

A request carries one input message and a reply inbox. NATS carries the
serialized messages directly, without HTTP framing. A missing `Content-Type`
on a request or data reply means binary protobuf. Data replies must match
the request encoding.

| Reply                             | Protocol headers                                   | Body                                    |
| --------------------------------- | -------------------------------------------------- | --------------------------------------- |
| Unary success or stream item      | No service error code or `grpc-status`             | One output message, possibly zero bytes |
| Successful end of a server stream | `grpc-status: 0`                                   | Empty                                   |
| Unary or stream failure           | `Nats-Service-Error-Code` and `Nats-Service-Error` | Complete `google.rpc.Status`            |

An empty payload alone never ends a stream. A missing terminal reply,
invalid status, timeout or disconnect fails the call. The service error
code takes precedence over a conflicting success status.

Unary and zero-item stream replies carry initial metadata and prefix
trailing fields with `Trailer-`. For nonempty streams, the first item
carries initial metadata and the terminal reply carries trailers.

## Service errors

`writeError(error, encoding, options)` returns `{ headers, data }`.
The body contains a complete `google.rpc.Status` with the original message.
`Nats-Service-Error-Code` mirrors the code. `Nats-Service-Error` carries a
trimmed, single-line copy of the message.

When forwarding received details as JSON, supply their schemas in
`WireOptions.registry`. Binary forwarding preserves the raw details without
a registry. If encoding fails, `writeError` throws a `ConnectError` with
`Code.Internal` and the original cause. A custom responder should catch this
error and send a fresh `Code.Internal` status without details in the requested
encoding so the caller receives a terminal reply.

`readError(headers, data, fallbackEncoding, options)` checks the service error
code before the caller decodes a data message. It returns `undefined` when the
code header is absent. Otherwise it returns a `ConnectError`.

- A single code from `1` through `16` takes precedence over conflicting body fields.
- A missing or matching message header preserves the body message. Conflicting headers take precedence.
- The comparison trims both copies and accepts one space per CR or LF or one per run. For example, a CRLF pair can appear as one or two spaces.
- The error reply's `Content-Type` selects the decoder. Only a missing header uses the fallback encoding.
- Unknown or repeated content types and invalid or repeated codes yield `Code.DataLoss`.
- An unreadable status preserves the service error code and header message when present.
- `ConnectError.findDetails()` exposes decoded details. `WireOptions.registry` supplies their JSON schemas.
