# Call a service over NATS

Use this guide with a generated protobuf-es service and a running NATS
responder. The example uses an unannotated `EchoService` with unary `Say`
and server-streaming `Watch` methods. Both accept and return a string wrapper.
Client-streaming and bidirectional methods use the same client. Pass an
async iterable of request messages instead of one message.

## Prepare the client

Build the package from the repository root with
`mise exec -- pnpm --dir tsworkspace --filter @trogonstack/connect-nats build`.
The application supplies `@bufbuild/protobuf`, `@connectrpc/connect` and `@nats-io/nats-core`.

Pass an established NATS.js `connection` from `wsconnect()` in a browser or
`connect()` from `@nats-io/transport-node` in Node. Use TLS and keep
credentials out of RPC headers. Grant the client permission to publish to
its RPC subjects and, for multi-input methods, to `{methodSubject}._rpc.*`.
Subscribe to its own reply namespace. If the broker scopes that namespace,
set `inboxPrefix` to match.

For methods with multiple subjects, [choose a publish subject](../reference/routing.md#client-selection)
with `selectSubject`. Grant publish access only to the selected routes and
their required stream subjects.

The transport uses the protobuf package (`example.echo.v1`) as the default
subject prefix. Set `subjectPrefix` only if the responder uses a different
namespace or the service has no package.

```ts
import { createClient } from '@connectrpc/connect';
import { createNatsTransport } from '@trogonstack/connect-nats';

const transport = createNatsTransport({ connection });
const client = createClient(EchoService, transport);
```

To forward request IDs and read them back in trailers, add
`allowedHeaders: ['x-request-id']` to the transport options. For multiple
services, pass their descriptors and the same routing options to
[`validateRoutes`](../reference/routing.md) to detect collisions at startup.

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

If the service defines a client-streaming or bidirectional method, pass an
async iterable of request messages. A bidirectional call can yield a reply
before that iterable ends.

The calls publish to `example.echo.v1.EchoService.Say` and
`example.echo.v1.EchoService.Watch`. If the call reports no responders,
check that the service is running and both sides resolve the same
[subjects](../reference/routing.md).

Pass an `AbortSignal` in the call options to cancel a request. Close the
connection when the application has finished using it.

[Client options and return values](../reference/transport.md)
