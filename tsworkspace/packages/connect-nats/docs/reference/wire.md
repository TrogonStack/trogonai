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

`WireOptions.allowedHeaders` is a case-insensitive list of application header names.
The default allows none. Only printable ASCII values can cross the boundary.
Credential, identity, routing and protocol fields stay reserved even if listed.

| Function                           | Result                             |
| ---------------------------------- | ---------------------------------- |
| `filterHeaders(source, options)`   | Filtered Web `Headers`.            |
| `toNatsHeaders(source, options)`   | NATS `MsgHdrs` from Web `Headers`. |
| `fromNatsHeaders(source, options)` | Web `Headers` from NATS `MsgHdrs`. |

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
