import type { DescMethod, DescMessage, DescMethodStreaming, DescMethodUnary, MessageShape } from '@bufbuild/protobuf';
import { Code, ConnectError, type ConnectRouter, type HandlerContext } from '@connectrpc/connect';
import { createAsyncIterable, createMethodUrl, mergeNonProtocolHeaders } from '@connectrpc/connect/protocol';

import { maxTimerMs } from './deadline.js';
import { RouteClaims } from './routing.js';
import { type NatsTransportOptions, prepareTransport } from './transport.js';

// Separate routers and broker connections may intentionally use identical subjects.
type RoutesByConnection = Map<NatsTransportOptions['connection'], ReadonlyMap<string, DescMethod>>;
const registered = new WeakMap<ConnectRouter, RoutesByConnection>();

function timeout(context: HandlerContext, limit?: number): number | undefined {
  const remaining = context.timeoutMs();
  if (remaining === undefined) return limit;
  if (remaining <= 0) throw new ConnectError('RPC deadline exceeded', Code.DeadlineExceeded);
  return Math.min(remaining, limit ?? maxTimerMs);
}

function supported(method: DescMethod): method is DescMethodUnary | DescMethodStreaming {
  return (
    method.methodKind === 'unary' ||
    method.methodKind === 'server_streaming' ||
    method.methodKind === 'client_streaming' ||
    method.methodKind === 'bidi_streaming'
  );
}

/**
 * Forward only the allowlisted RPCs through the router's enabled HTTP protocols.
 * An explicit timeoutMs caps the remaining client deadline at the gateway.
 */
export function registerNatsRoutes(
  router: ConnectRouter,
  methods: readonly DescMethod[],
  options: NatsTransportOptions,
): void {
  if (!methods.every(supported)) throw new ConnectError('Unsupported RPC kind', Code.Unimplemented);
  const selected: readonly (DescMethodUnary | DescMethodStreaming)[] = methods;
  const paths = new Set(router.handlers.map((handler) => handler.requestPath));
  for (const method of selected) {
    const path = createMethodUrl('', method);
    if (paths.has(path)) {
      throw new ConnectError(`RPC route already registered: ${path}`, Code.AlreadyExists);
    }
    paths.add(path);
  }
  const connections: RoutesByConnection = registered.get(router) ?? new Map();
  const { connection, timeoutMs, ...settings } = options;
  const { transport, routes, metadata } = prepareTransport({ ...settings, connection, timeoutMs }, selected);
  const allRoutes = new RouteClaims(connections.get(connection));
  for (const [subject, method] of routes.methods) allRoutes.claim([subject], method);

  async function openStream<I extends DescMessage, O extends DescMessage>(
    method: DescMethodStreaming<I, O>,
    input: AsyncIterable<MessageShape<I>>,
    context: HandlerContext,
  ) {
    const response = await transport.stream(
      method,
      context.signal,
      timeout(context, timeoutMs),
      metadata.filter(context.requestHeader),
      input,
      context.values,
    );
    mergeNonProtocolHeaders(context.responseHeader, response.header);
    return response;
  }

  for (const method of selected) {
    if (method.methodKind === 'unary') {
      router.rpc(method, async (request, context) => {
        const response = await transport.unary(
          method,
          context.signal,
          timeout(context, timeoutMs),
          metadata.filter(context.requestHeader),
          request,
          context.values,
        );
        mergeNonProtocolHeaders(context.responseHeader, response.header);
        mergeNonProtocolHeaders(context.responseTrailer, response.trailer);
        return response.message;
      });
    } else if (method.methodKind === 'server_streaming') {
      router.rpc(method, async function* (request, context) {
        const response = await openStream(method, createAsyncIterable([request]), context);
        yield* response.message;
        mergeNonProtocolHeaders(context.responseTrailer, response.trailer);
      });
    } else if (method.methodKind === 'client_streaming') {
      router.rpc(method, async (requests, context) => {
        const response = await openStream(method, requests, context);
        let message;
        for await (const item of response.message) {
          if (message !== undefined) throw new ConnectError('Extra NATS client-streaming response', Code.DataLoss);
          message = item;
        }
        if (message === undefined) {
          throw new ConnectError('Invalid NATS client-streaming response', Code.DataLoss);
        }
        mergeNonProtocolHeaders(context.responseTrailer, response.trailer);
        return message;
      });
    } else {
      router.rpc(method, async function* (requests, context) {
        const response = await openStream(method, requests, context);
        yield* response.message;
        mergeNonProtocolHeaders(context.responseTrailer, response.trailer);
      });
    }
  }
  connections.set(connection, allRoutes.methods);
  registered.set(router, connections);
}
