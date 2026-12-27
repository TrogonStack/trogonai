# Service registration and discovery

`registerNatsService(options, descriptor, implementation)` registers every
RPC as a NATS micro endpoint and returns a promise for the NATS service.
It rejects a service containing a client-streaming or bidirectional method
before subscribing.

## NatsServiceOptions

| Option         | Default   | Meaning                                                                              |
| -------------- | --------- | ------------------------------------------------------------------------------------ |
| `connection`   | Required  | Caller-owned NATS.js connection.                                                     |
| `inboxPrefix`  | `_INBOX`  | Requests with a missing reply or a reply outside this namespace are ignored.         |
| `queue`        | `q`       | Nonempty queue group shared by service replicas.                                     |
| `maxTimeoutMs` | `300_000` | Handler deadline cap in milliseconds. Also applies when the request has no deadline. |
| `version`      | `0.0.0`   | Fallback when the service descriptor omits the version.                              |
| `interceptors` | None      | Connect server interceptors.                                                         |

The responder also accepts [routing options](routing.md) and the
[wire options](wire.md) `allowedHeaders` and `registry`.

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
endpoint metadata. Native NATS micro clients can use the standard
discovery and statistics requests.
