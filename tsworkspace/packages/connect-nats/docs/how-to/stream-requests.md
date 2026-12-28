# Send a stream of requests

Use a client-streaming method when the caller needs one result for the
whole input. Use a bidirectional method when the caller needs replies
while it is still sending messages.

This guide uses two methods on a generated `EchoService`. Each message
is a `google.protobuf.StringValue`.

```proto
service EchoService {
  rpc Join(stream google.protobuf.StringValue) returns (google.protobuf.StringValue);
  rpc Chat(stream google.protobuf.StringValue) returns (stream google.protobuf.StringValue);
}
```

## Register both handlers

Start with the [service setup](serve-a-service.md). For each streaming
method, allow the client to publish and the responder to subscribe to
`{methodSubject}._rpc.*`. Keep subscriptions to the method and call subjects
private to the service. Both handlers receive an async iterable. Let the
loop finish to read the entire request.

```ts
import { registerNatsService } from '@trogonstack/connect-nats';

const service = await registerNatsService({ connection }, EchoService, {
  async join(inputs) {
    let value = '';
    for await (const input of inputs) value += input.value;
    return { value };
  },
  async *chat(inputs) {
    yield { value: 'ready' };
    for await (const input of inputs) yield input;
  },
});
```

## Send messages from the client

Create a [NATS client](call-a-service.md) for the same descriptor.
Pass a fresh async iterable to each call.

```ts
async function* words() {
  yield { value: 'good' };
  yield { value: 'bye' };
}

const joined = await client.join(words(), { timeoutMs: 2_000 });
console.log(joined.value); // goodbye

for await (const message of client.chat(words(), { timeoutMs: 2_000 })) {
  console.log(message.value); // ready, good, bye
}
```

Returning from the input generator ends the request. Keep reading
`chat` until the responder finishes to receive its remaining replies and
trailers. A handler can also send a greeting before it reads any input.

Use a deadline for the entire call. If your generator waits on another
operation, pass the same `AbortSignal` to that operation and the RPC so
that canceling the call interrupts the wait.

[How one responder handles the whole stream](../explanation/rpc-lifecycle.md#why-a-request-stream-stays-with-one-responder)
