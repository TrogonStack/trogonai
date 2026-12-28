# Serve a Connect implementation on NATS

Use `registerNatsService` with a caller-owned NATS.js `connection` and a
generated protobuf-es service. This example pairs with the
[direct client](call-a-service.md). Both use the protobuf package of the
unannotated `EchoService` as the subject prefix. For a custom namespace,
set the same `subjectPrefix` on the responder and client.

## Configure permissions

Grant the service permission to subscribe to its RPC subjects and, for
multi-input methods, to `{methodSubject}._rpc.*`. Publish replies under the
clients' inbox namespace. Keep the method and inbox namespaces separate.
Allow enough replies for streams and their terminal messages.
Set `inboxPrefix` if the clients use a custom reply namespace.

Authorize calls in your application and enforce inbox ownership at the
broker. A matching reply prefix alone does not authenticate a caller.

For request streams, restrict subscriptions to the method and its
`_rpc.*` subjects to trusted responders. Use TLS. Keep
[`Nats-Rpc-Token`](../reference/wire.md#multi-input-streams) private.
Isolate mutually untrusted clients with separate NATS accounts or
broker-enforced subject permissions. Grant each client access only to
the method and call namespace it needs and its own reply inboxes.

## Register handlers

```ts
import { registerNatsService } from '@trogonstack/connect-nats';

const service = await registerNatsService(
  { connection, version: '1.0.0', allowedHeaders: ['x-request-id'] },
  EchoService,
  {
    say(request, context) {
      const id = context.requestHeader.get('x-request-id');
      if (id) context.responseTrailer.set('x-request-id', id);
      return request;
    },
    async *watch(request, context) {
      if (!context.signal.aborted) yield request;
    },
  },
);
```

A client-streaming handler receives an async iterable and returns one
message. A bidirectional handler receives an async iterable and may yield
before that iterable ends.

Call `say` from the client and check that the reply repeats the input.
The `watch` handler yields the input once and then finishes. The responder
sends the stream completion reply automatically.

To check unary trailers, send an allowed `x-request-id` header and read it
from `response.trailer` after `await transport.unary(...)`, or use the
client's `onTrailer` callback. Leave `grpc-status` to the responder. It
marks [stream completion](../reference/wire.md) only.

Use Connect server `interceptors` for shared logic. Check `context.signal`
during long-running work. Throw a `ConnectError` for a failure the caller
should see. Unexpected exceptions return a generic internal error.

Put header-based authorization first, before reading any input or calling
`next`. Set [`maxConcurrentStreams`](../reference/responder.md#natsserviceoptions)
to limit concurrent request streams across the registration. Budget for
each registration and replica separately. Apply broker limits as well
when callers share a connection or account.

## Shut down

Call `await service.stop()` to unregister the endpoints and abort active
handlers. Close the shared connection separately when its other users
have finished.

[Service registration and discovery](../reference/responder.md)
