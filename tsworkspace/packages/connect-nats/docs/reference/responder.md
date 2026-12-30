# Service registration and discovery

`registerNatsService(options, descriptor, implementation)` registers one
NATS micro endpoint for each distinct subject of each RPC and returns a
promise for the NATS service. All subjects for a method share its handler,
queue group and metadata. Allow the responder to subscribe to every subject.
Client-streaming and bidirectional methods use the
[multi-input handshake](wire.md#multi-input-streams). Keep the
`{methodSubject}._rpc.*` namespace clear of other endpoints.

## NatsServiceOptions

| Option                 | Default   | Meaning                                                                                 |
| ---------------------- | --------- | --------------------------------------------------------------------------------------- |
| `connection`           | Required  | Caller-owned NATS.js connection.                                                        |
| `inboxPrefix`          | `_INBOX`  | Requests with a missing reply or a reply outside this namespace are ignored.            |
| `queue`                | `q`       | Nonempty queue group shared by service replicas.                                        |
| `maxTimeoutMs`         | `300_000` | Handler deadline cap in milliseconds. Also applies when the request has no deadline.    |
| `maxPendingMessages`   | `256`     | Maximum unread stream inputs or outputs per multi-input call.                           |
| `maxConcurrentStreams` | `256`     | Maximum simultaneous client-streaming and bidirectional calls per service registration. |
| `version`              | `0.0.0`   | Fallback when the service descriptor omits the version.                                 |
| `interceptors`         | None      | Connect server interceptors.                                                            |

The responder also accepts [routing options](routing.md) and the
[wire options](wire.md) `allowedHeaders` and `registry`.

The open request is queue-balanced on the method subject. The winning
replica then subscribes to that call's `{methodSubject}._rpc.{callId}`
subject, so later inputs stay on the same replica. Grant the service
permission to subscribe to `{methodSubject}._rpc.*` as well as the method
subject.

`maxConcurrentStreams` must be a positive safe integer. All multi-input
methods in one registration share the limit. Each call occupies a slot
through authorization, the handshake and the response, even after the
client finishes sending. When no slot is available, the responder returns
`Code.ResourceExhausted` before invoking an interceptor or subscribing to
the call subject. Unary and server-streaming calls use no slots.

An interceptor can reject a call from the request headers before the
responder subscribes to the per-call subject. Reading input starts the
handshake, as does forwarding the request to the handler. A successful
response supplied directly by an interceptor also requires the handshake.

Each registration listens on `{methodSubject}._rpc.cancel` for every
subject of each multi-input method until the service stops. This lets a client cancel
while an interceptor is waiting for authorization. A matching cancel
aborts the request signal and releases the slot immediately. Pass
`request.signal` to work started by an interceptor so it can stop too.

## Service errors

If the responder cannot encode a handler's error details, it ends the call
with `Code.Internal` in the requested encoding. This also applies after a
stream has sent data. The reply omits the original message and details.

If an error exceeds `max_payload`, the responder retries once with only the
status code and protocol headers in the same encoding. If that reply also
exceeds the limit or the connection is draining or closed, the caller may
receive no terminal reply. Set a deadline to bound the wait.

## Native discovery

The service name is the protobuf service's short name. Service options
supply its version, description and metadata. Method options supply
endpoint metadata. A method with one subject retains its protobuf name.
For multiple subjects, endpoints are numbered in ascending UTF-8 byte
order of the subjects, for example `Say-1` and `Say-2`. Adding a route
can change the numbers. Use the advertised subject to identify a route.
Discovery and statistics report each endpoint separately.
