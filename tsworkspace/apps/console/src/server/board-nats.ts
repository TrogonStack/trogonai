import { readFile } from 'node:fs/promises';
import type { IncomingMessage, ServerResponse } from 'node:http';

import type { DescMethod } from '@bufbuild/protobuf';
import { ConnectError, createConnectRouter, type Interceptor } from '@connectrpc/connect';
import { universalRequestFromNodeRequest, universalResponseToNodeResponse } from '@connectrpc/connect-node';
import { connect, credsAuthenticator, type NatsConnection } from '@nats-io/transport-node';
import { board } from '@trogonai/proto';
import { registerNatsRoutes } from '@trogonstack/connect-nats';

import type { BoardNatsConfig } from './board-nats-config.ts';

type Forward = (
  req: IncomingMessage,
  res: ServerResponse,
  headers: Record<string, string>,
  unauthorized: () => void,
) => Promise<void>;

// The transport allowlist applies in both directions. A responder must never be able to
// reflect the gateway's credentials into HTTP headers, end-stream metadata or errors.
const credentials = ['authorization', 'board-session'];
function removeCredentials(error: unknown): never {
  if (error instanceof ConnectError) {
    for (const name of credentials) error.metadata.delete(name);
  }
  throw error;
}

const requestCredentialsOnly: Interceptor = (next) => async (request) => {
  const reply = await next(request).catch(removeCredentials);
  const metadata = { header: new Headers(), trailer: new Headers() };
  if (!reply.stream) return { ...reply, ...metadata };
  async function* messages<T>(source: AsyncIterable<T>) {
    try {
      yield* source;
    } catch (error) {
      removeCredentials(error);
    }
  }
  return { ...reply, ...metadata, message: messages(reply.message) };
};

/** The transport uses a sole declared subject automatically. For multiple routes,
 * keep the existing package-method subject or let registration reject the ambiguity. */
export function selectBoardSubject(method: DescMethod, subjects: readonly string[]) {
  if (subjects.length === 1) return undefined;
  const packageSubject = `${method.parent.file.proto.package}.${method.name}`;
  return subjects.find((subject) => subject === packageSubject);
}

export function boardNatsRoutes(
  connection: NatsConnection,
  methods: readonly string[],
  options: Pick<BoardNatsConfig, 'inboxPrefix' | 'tail'>,
): ReadonlyMap<string, Forward> {
  const router = createConnectRouter({
    grpc: false,
    grpcWeb: false,
    requireConnectProtocolHeader: true,
    readMaxBytes: 4 * 1024 * 1024,
  });
  const selected = board.BoardService.methods.filter(
    (method) =>
      methods.includes(method.name) && (method.methodKind === 'unary' || (options.tail && method.name === 'Tail')),
  );
  registerNatsRoutes(router, selected, {
    connection,
    selectSubject: selectBoardSubject,
    inboxPrefix: options.inboxPrefix,
    allowedHeaders: credentials,
    timeoutMs: 75_000,
    interceptors: [requestCredentialsOnly],
  });

  const routes = new Map<string, Forward>();
  for (const handler of router.handlers) {
    routes.set(handler.requestPath, async (req, res, headers, unauthorized) => {
      const request = universalRequestFromNodeRequest(req, res, undefined, undefined);
      const response = await handler({ ...request, header: new Headers(headers) });
      if (response.status === 401) unauthorized();
      await universalResponseToNodeResponse(response, res);
    });
  }
  return routes;
}

export async function openBoardNats(config: BoardNatsConfig, methods: readonly string[]) {
  const connection = await connect({
    servers: config.server,
    tls: { caFile: config.caFile },
    authenticator: credsAuthenticator(await readFile(config.credsFile)),
    inboxPrefix: config.inboxPrefix,
    maxReconnectAttempts: -1,
  });
  try {
    const routes = boardNatsRoutes(connection, methods, config);
    return { routes, close: () => connection.close() };
  } catch (error) {
    await connection.close();
    throw error;
  }
}
