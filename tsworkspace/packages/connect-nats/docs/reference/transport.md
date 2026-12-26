# NATS transport

`createNatsTransport(options)` returns a Connect `Transport` for unary and
server-streaming methods. Client-streaming and bidirectional methods fail
with `Code.Unimplemented` before publication.

## Options

| Option               | Default         | Meaning                                                                        |
| -------------------- | --------------- | ------------------------------------------------------------------------------ |
| `connection`         | Required        | Caller-owned NATS.js connection.                                               |
| `inboxPrefix`        | `_INBOX`        | Reply namespace. Each RPC uses a fresh inbox.                                  |
| `timeoutMs`          | `30_000`        | Default deadline in milliseconds. Per-call timeouts take precedence.           |
| `maxPendingMessages` | `256`           | Maximum unread replies per call. Overflow fails with `Code.ResourceExhausted`. |
| `encoding`           | Service default | Binary protobuf or protobuf JSON, subject to the service restriction.          |
| `interceptors`       | None            | Connect client interceptors.                                                   |

The transport also accepts [routing options](routing.md) and the
[wire options](wire.md) `allowedHeaders` and `registry`.
Distinct methods on one transport must resolve to distinct subjects.

## Return values

| Call                    | Available immediately | Available after waiting                                                                                               |
| ----------------------- | --------------------- | --------------------------------------------------------------------------------------------------------------------- |
| `client.say(...)`       | Promise               | The response message.                                                                                                 |
| `client.watch(...)`     | Async iterable        | Each iteration yields one response message.                                                                           |
| `transport.unary(...)`  | Promise               | A response with `message`, `header` and `trailer`.                                                                    |
| `transport.stream(...)` | Promise               | The first reply makes `header` and the `message` async iterable available. The `trailer` is complete after iteration. |

The transport accepts positive timeouts up to 2,147,483,647 ms and forwards
the remaining time as `grpc-timeout`. When milliseconds exceed the header's
eight-digit limit, the transport rounds down to whole seconds.

Cancellation and early loop exit release the local inbox. Core NATS cannot
cancel a running remote handler. A timed-out write may already have taken
effect. The transport provides no automatic retries or stream resumption.
