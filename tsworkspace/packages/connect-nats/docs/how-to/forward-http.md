# Forward Connect, gRPC and gRPC-Web calls to NATS

Use an HTTP gateway when callers already use Connect, gRPC or gRPC-Web.
The gateway needs a NATS.js `connection`, the generated service descriptor
and a running [NATS responder](serve-a-service.md).

## Register the public methods

Pass only the methods that HTTP callers may use. This example exposes
`Say` and `Watch` on the unannotated `EchoService` used by the direct client.

```ts
import { connectNodeAdapter } from '@connectrpc/connect-node';
import { registerNatsRoutes } from '@trogonstack/connect-nats';

const handler = connectNodeAdapter({
  routes(router) {
    registerNatsRoutes(router, [EchoService.method.say, EchoService.method.watch], {
      connection,
      allowedHeaders: ['x-request-id'],
      timeoutMs: 10_000,
    });
  },
});
```

The gateway prepares the selected methods at registration. If a method
supports multiple subjects, pass [`selectSubject`](../reference/routing.md#client-selection)
in the gateway options to choose one before serving HTTP requests. It rejects
duplicate HTTP paths and checks for NATS subject collisions across
registrations on the same router and connection. New methods stay private
until added to the list. Unary, server-streaming, client-streaming and
bidirectional methods use the same registration. For [streaming input](stream-requests.md),
the client passes an async iterable of request messages. Grant the gateway
publish access to the method subject and `{methodSubject}._rpc.*`.

## Mount the handler

Authenticate callers and authorize requests in the HTTP server's middleware.
Keep session cookies and bearer tokens at the gateway. Review
[`allowedHeaders`](../reference/wire.md#metadata) in both directions before
deploying. Listing `Authorization` or `Cookie` forwards those fields to NATS.

Mount `handler` on an HTTP/2 server for gRPC. Bidirectional calls also need
HTTP/2. Node HTTP/2 clients for Connect, gRPC and gRPC-Web can call every
RPC kind the gateway exposes. Browser `fetch` clients typically support
unary and server streaming only. The Connect adapter handles HTTP framing,
trailers and stream completion. The gateway releases the inbox on HTTP
cancellation.

Set `timeoutMs` to cap the remaining client deadline. Without a configured
cap, the gateway limits client deadlines to 2,147,483,647 ms, the maximum
JavaScript timer delay. If neither side sets a deadline, the transport
defaults to 30 seconds.

Call `Say` with an existing client. The HTTP path is
`/example.echo.v1.EchoService/Say`. By default the gateway uses the
protobuf package as the prefix and publishes to `example.echo.v1.EchoService.Say`.
If the responder uses a custom prefix, set `subjectPrefix` to match it.

[How the HTTP path and NATS subject differ](../explanation/subject-names.md)
