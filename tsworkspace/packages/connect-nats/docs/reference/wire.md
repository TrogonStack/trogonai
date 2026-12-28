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
format, deadline, reply status, trailer framing or stream controls.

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

A unary or server-streaming request carries one input message and a reply
inbox. NATS carries the serialized messages directly, without HTTP framing.
A missing `Content-Type` on a request or data reply means binary protobuf.
Data replies must match the request encoding.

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
A client-streaming success is one data reply with the same header and
`Trailer-` layout as unary.

## Multi-input streams

Client-streaming and bidirectional methods use a separate handshake so one
queue replica owns the call. Unary and server-streaming requests keep the
single-message wire above and reject `Nats-Rpc-Stream` controls.

1. The client publishes an empty `open` request to the method subject. The
   reply inbox is the existing call inbox. The client sets
   `Nats-Rpc-Stream: open`, a fresh `Nats-Rpc-Call` id, an independent
   `Nats-Rpc-Token` and `Nats-Rpc-Window`.
2. The replica that receives the open binds `{methodSubject}._rpc.{callId}`
   and replies with an empty `ack` that repeats the negotiated window.
3. The client publishes later inputs only to the subject it derived from
   its own call id. A reply cannot name a different subject. Every frame on
   this subject carries the token from the open, including credits, the
   half-close and any cancellation retries.
4. Results, service errors and the bidirectional `grpc-status: 0`
   terminator still use the original reply inbox.

| Control                   | Direction              | Meaning                                     |
| ------------------------- | ---------------------- | ------------------------------------------- |
| `Nats-Rpc-Stream: open`   | Client to method       | Start one call and advertise the window.    |
| `Nats-Rpc-Stream: ack`    | Replica to inbox       | Confirm the bind and the negotiated window. |
| `Nats-Rpc-Stream: end`    | Client to call subject | Half-close the request stream.              |
| `Nats-Rpc-Stream: cancel` | Either direction       | Abort the call.                             |
| `Nats-Rpc-Stream: credit` | Either direction       | Allow the peer to send more data.           |

A data message has no `Nats-Rpc-Stream` header. An empty body is a valid
protobuf message. Controls must have an empty body.
`Nats-Rpc-Call` is a single token of 8 to 64 letters, digits, `_` or `-`.
The `_rpc` token is reserved under each multi-input method subject.

Before the client receives `ack`, it sends `cancel` to
`{methodSubject}._rpc.cancel` with the original `Nats-Rpc-Call` and
`Nats-Rpc-Token`. Each replica listens without a queue group. Only the
replica with a matching method, call id and token aborts the call. The
match stays valid if the acknowledgement is in flight. After receiving
`ack`, the client sends `cancel` to the per-call subject, including after
half-close. Retries use the original cancellation subject and headers.

`Nats-Rpc-Token` is a fresh, randomly generated lowercase UUIDv4 distinct
from the call id. The responder rejects an open without a valid token.
On the call subject it ignores frames with missing, repeated or mismatched
tokens before processing data or controls. The token stays out of subjects,
replies and application metadata.

The token proves possession of the value supplied on the open. Anyone who
can read an open or a subsequent client frame can copy it. Restrict access
to both subjects and keep protocol headers out of logs. Use broker permissions
and application authorization to establish caller identity.

Each side starts with the negotiated window of outstanding data messages
and sends `Nats-Rpc-Credit: 1` after consuming a data message. A credit
lets the peer send another message. The window is the smaller of the
two `maxPendingMessages` values, capped at 65,536. A peer that exceeds the
window fails the call with `Code.ResourceExhausted`. Terminal replies and
service errors do not consume output credit.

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
