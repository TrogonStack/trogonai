# Call a service over NATS

Use this guide with a generated protobuf-es service and a running NATS
responder. The example uses an unannotated `EchoService` with unary `Say`
and server-streaming `Watch` methods. Both accept and return a string wrapper.

## Prepare the client

Build the package from the repository root with
`mise exec -- pnpm --dir tsworkspace --filter @trogonstack/connect-nats build`.
The application supplies `@bufbuild/protobuf`, `@connectrpc/connect` and `@nats-io/nats-core`.

Pass an established NATS.js `connection` from `wsconnect()` in a browser or
`connect()` from `@nats-io/transport-node` in Node. Use TLS and keep
credentials out of RPC headers. Grant the client permission to publish to
its RPC subjects and subscribe to its own reply namespace. If the broker
scopes that namespace, set `inboxPrefix` to match.

Use the responder's prefix. If the application loads several services,
pass all their descriptors to `validateRoutes` to detect collisions at startup.

```ts
import { createClient } from '@connectrpc/connect';
import { createNatsTransport, validateRoutes } from '@trogonstack/connect-nats';

const routing = { subjectPrefix: 'example.echo.v1' };
validateRoutes([EchoService], routing);
const transport = createNatsTransport({ connection, ...routing, allowedHeaders: ['x-request-id'] });
const client = createClient(EchoService, transport);
```

## Make calls

Reuse the client. Set a deadline on the unary call and iterate the stream
until the responder finishes or you have the data you need.

```ts
const reply = await client.say({ value: 'hello' }, { timeoutMs: 2_000 });
console.log(reply.value);

for await (const item of client.watch({ value: 'updates' })) {
  console.log(item.value);
}
```

The calls publish to `example.echo.v1.EchoService.Say` and
`example.echo.v1.EchoService.Watch`. If the call reports no responders,
check that the service is running and both sides resolve the same
[subjects](../reference/routing.md).

Pass an `AbortSignal` in the call options to cancel a request. Close the
connection when the application has finished using it.

[Client options and return values](../reference/transport.md)
