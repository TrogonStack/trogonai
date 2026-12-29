# NATS transport

`createNatsTransport(options)` returns a Connect `Transport` for unary,
server-streaming, client-streaming and bidirectional methods.

## Options

| Option               | Default         | Meaning                                                                                                                |
| -------------------- | --------------- | ---------------------------------------------------------------------------------------------------------------------- |
| `connection`         | Required        | Caller-owned NATS.js connection.                                                                                       |
| `inboxPrefix`        | `_INBOX`        | Reply namespace. Each RPC uses a fresh inbox.                                                                          |
| `timeoutMs`          | `30_000`        | Default deadline in milliseconds. Per-call timeouts take precedence.                                                   |
| `maxPendingMessages` | `256`           | Maximum unread replies per call. Also the advertised multi-input window. Overflow fails with `Code.ResourceExhausted`. |
| `encoding`           | Service default | Binary protobuf or protobuf JSON, subject to the service restriction.                                                  |
| `interceptors`       | None            | Connect client interceptors.                                                                                           |
| `selectSubject`      | Sole candidate  | Select one allowed publish subject for each method with multiple routes.                                               |

The transport also accepts [routing options](routing.md) and the
[wire options](wire.md) `allowedHeaders` and `registry`.
Distinct methods on one transport must have disjoint subject sets, even
when the selected publish subjects differ.

## Return values

| Call                    | Available immediately | Available after waiting                                                                                               |
| ----------------------- | --------------------- | --------------------------------------------------------------------------------------------------------------------- |
| `client.say(...)`       | Promise               | The response message.                                                                                                 |
| `client.watch(...)`     | Async iterable        | Each iteration yields one response message.                                                                           |
| `transport.unary(...)`  | Promise               | A response with `message`, `header` and `trailer`.                                                                    |
| `transport.stream(...)` | Promise               | The first reply makes `header` and the `message` async iterable available. The `trailer` is complete after iteration. |

Unary `say` still takes one request message. A client-streaming `say` takes
an async iterable and resolves to one response. A bidirectional `watch`
takes an async iterable and yields responses as they arrive, including
before the request stream ends.

The transport accepts positive timeouts up to 2,147,483,647 ms and forwards
the remaining time as `grpc-timeout`. When milliseconds exceed the header's
eight-digit limit, the transport rounds down to whole seconds.

Cancellation and early loop exit release the local inbox. For an open
client-streaming or bidirectional call, the transport also sends a
best-effort cancel to the responder, even after the client finishes
sending input. Before acknowledgement, cancellation uses
`{methodSubject}._rpc.cancel` so it can reach a responder still checking
authorization. After acknowledgement it uses the call subject. Both
subjects fall under the same `{methodSubject}._rpc.*` publish grant.
A disconnect fails the local call with `Code.Unavailable`.

If an interceptor replaces the request stream, cleanup closes the active
input and any original input the interceptor started reading. A pending
Web Stream read is canceled and its reader lock released without waiting
for the producer to finish cleanup.

Each connection keeps up to 256 of the most recent cancels that the
broker has yet to confirm. Each expires at the call deadline or 30 seconds
after cancellation, whichever comes first. The transport retries each
pending cancel once per reconnect until the broker confirms receipt or
the cancel expires. It never replays requests or resumes a stream. If the
cancel cannot reach the responder, the responder's deadline limits how
long the handler can run.

Core NATS cannot cancel a unary or server-streaming remote handler.
A timed-out write may already have taken effect.

Multi-input calls publish later inputs to `{methodSubject}._rpc.{callId}`.
Grant the client permission to publish to that per-call namespace and to
subscribe to its reply inbox. See the [wire handshake](wire.md#multi-input-streams).
