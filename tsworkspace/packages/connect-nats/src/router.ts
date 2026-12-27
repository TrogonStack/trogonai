import type { DescMethod, DescMethodServerStreaming, DescMethodUnary } from '@bufbuild/protobuf';
import { Code, ConnectError, type ConnectRouter, type HandlerContext } from '@connectrpc/connect';
import { createAsyncIterable, createMethodUrl, mergeNonProtocolHeaders } from '@connectrpc/connect/protocol';

import { maxTimerMs } from './deadline.js';
import { claimSubject } from './routing.js';
import { type NatsTransportOptions, prepareTransport } from './transport.js';

// Separate routers and broker connections may intentionally use identical subjects.
type RoutesByConnection = Map<NatsTransportOptions['connection'], ReadonlyMap<string, DescMethod>>;
const registered = new WeakMap<ConnectRouter, RoutesByConnection>();

function acceptsSingleRequest(method: DescMethod): method is DescMethodUnary | DescMethodServerStreaming {
  return method.methodKind === 'unary' || method.methodKind === 'server_streaming';
}

function timeout(context: HandlerContext, limit?: number): number | undefined {
  const remaining = context.timeoutMs();
  if (remaining === undefined) return limit;
  if (remaining <= 0) throw new ConnectError('RPC deadline exceeded', Code.DeadlineExceeded);
  return Math.min(remaining, limit ?? maxTimerMs);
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
  if (!methods.every(acceptsSingleRequest)) {
    throw new ConnectError('NATS routes require a single request per RPC', Code.Unimplemented);
  }
  const paths = new Set(router.handlers.map((handler) => handler.requestPath));
  for (const method of methods) {
    const path = createMethodUrl('', method);
    if (paths.has(path)) {
      throw new ConnectError(`RPC route already registered: ${path}`, Code.AlreadyExists);
    }
    paths.add(path);
  }
  const connections: RoutesByConnection = registered.get(router) ?? new Map();
  const { connection, timeoutMs } = options;
  const { transport, routes, metadata } = prepareTransport(options, methods);
  const allRoutes = new Map(connections.get(connection));
  for (const [subject, method] of routes) claimSubject(allRoutes, subject, method);

  for (const method of methods) {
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
    } else {
      router.rpc(method, async function* (request, context) {
        const response = await transport.stream(
          method,
          context.signal,
          timeout(context, timeoutMs),
          metadata.filter(context.requestHeader),
          createAsyncIterable([request]),
          context.values,
        );
        mergeNonProtocolHeaders(context.responseHeader, response.header);
        yield* response.message;
        mergeNonProtocolHeaders(context.responseTrailer, response.trailer);
      });
    }
  }
  connections.set(connection, allRoutes);
  registered.set(router, connections);
}
