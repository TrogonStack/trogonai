import type { GenService } from '@bufbuild/protobuf/codegenv2';
import type { StringValue, StringValueSchema } from '@bufbuild/protobuf/wkt';
import { type ConnectRouter, createClient } from '@connectrpc/connect';
import type { NatsConnection } from '@nats-io/nats-core';
import { createNatsTransport, registerNatsRoutes, registerNatsService } from '@trogonstack/connect-nats';

// Same type shape emitted by protoc-gen-es for the test fixture.
type EchoMethod = { input: typeof StringValueSchema; output: typeof StringValueSchema };
declare const echo: GenService<{
  say: EchoMethod & { methodKind: 'unary' };
  watch: EchoMethod & { methodKind: 'server_streaming' };
}>;
declare const duplex: GenService<{
  say: EchoMethod & { methodKind: 'client_streaming' };
  watch: EchoMethod & { methodKind: 'bidi_streaming' };
}>;
declare const connection: NatsConnection;
declare const router: ConnectRouter;
declare const inputs: AsyncIterable<{ value: string }>;

const options = { connection };
const client = createClient(echo, createNatsTransport(options));
const unary: Promise<StringValue> = client.say({ value: 'hello' });
const stream: AsyncIterable<StringValue> = client.watch({ value: 'world' });
const duplexClient = createClient(duplex, createNatsTransport(options));
const collected: Promise<StringValue> = duplexClient.say(inputs);
const conversation: AsyncIterable<StringValue> = duplexClient.watch(inputs);
// @ts-expect-error The input type comes from the descriptor.
client.say({ value: 42 });
// @ts-expect-error A gateway can expose only explicitly selected RPCs.
registerNatsRoutes(router, [echo], options);
registerNatsRoutes(router, [echo.method.say], options);
registerNatsRoutes(router, [duplex.method.say, duplex.method.watch], options);

void registerNatsService(options, echo, {
  say(request) {
    return { value: request.value.toUpperCase() };
  },
  async *watch(request, context) {
    if (!context.signal.aborted) yield request;
  },
});
void registerNatsService(options, duplex, {
  async say(requests) {
    let value = '';
    for await (const request of requests) value = request.value;
    return { value };
  },
  async *watch(requests, context) {
    for await (const request of requests) {
      if (!context.signal.aborted) yield request;
    }
  },
});

export { unary, stream, collected, conversation };
