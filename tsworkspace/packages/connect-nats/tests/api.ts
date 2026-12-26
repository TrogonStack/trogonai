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
declare const connection: NatsConnection;
declare const router: ConnectRouter;

const options = { connection, subjectPrefix: 'api.v1' };
const client = createClient(echo, createNatsTransport(options));
const unary: Promise<StringValue> = client.say({ value: 'hello' });
const stream: AsyncIterable<StringValue> = client.watch({ value: 'world' });
// @ts-expect-error The input type comes from the descriptor.
client.say({ value: 42 });
// @ts-expect-error A gateway can expose only explicitly selected RPCs.
registerNatsRoutes(router, [echo], options);
registerNatsRoutes(router, [echo.method.say], options);

void registerNatsService(options, echo, {
  say(request) {
    return { value: request.value.toUpperCase() };
  },
  async *watch(request, context) {
    if (!context.signal.aborted) yield request;
  },
});

export { unary, stream };
