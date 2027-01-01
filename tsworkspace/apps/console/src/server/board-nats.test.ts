import { once } from 'node:events';
import { createServer } from 'node:http';

import { Code, ConnectError, createClient } from '@connectrpc/connect';
import { createConnectTransport } from '@connectrpc/connect-node';
import { headers, type MsgHdrs, type NatsConnection } from '@nats-io/transport-node';
import { board } from '@trogonai/proto';
import { expect, it, onTestFinished, vi } from 'vitest';

import { boardGateway, boardMethods, boardServiceName, boardTokenStore, consolePageRequest } from './board-gateway';
import { boardNatsRoutes, selectBoardSubject } from './board-nats';
import { boardNatsConfig, startBoardNats } from './board-nats-config';

const config = {
  TROGONAI_BOARD_NATS_URL: 'tls://nats.example.test:4222',
  TROGONAI_BOARD_NATS_CREDS_FILE: '/run/board/credentials.creds',
  TROGONAI_BOARD_NATS_INBOX_PREFIX: '_INBOX.console',
};

it('only starts with the Board dashboard and an HTTP upstream for REST', async () => {
  await expect(startBoardNats({}, false)).resolves.toBeUndefined();
  await expect(startBoardNats(config, true)).rejects.toThrow('HTTP upstream');
  await expect(
    startBoardNats({ ...config, TROGONAI_BOARD_UPSTREAM_URL: 'https://board.example.test' }, false),
  ).rejects.toThrow('Board dashboard');
});

it('requires an explicit TLS endpoint, scoped inbox and dedicated credentials', () => {
  expect(boardNatsConfig({})).toBeUndefined();
  expect(boardNatsConfig(config)?.tail).toBe(false);
  expect(boardNatsConfig({ ...config, TROGONAI_BOARD_NATS_TAIL: 'true' })?.tail).toBe(true);
  for (const invalid of [
    { TROGONAI_BOARD_NATS_URL: 'nats://localhost:4222' },
    { TROGONAI_BOARD_NATS_URL: 'tls://user@localhost:4222' },
    { TROGONAI_BOARD_NATS_CREDS_FILE: undefined },
    { TROGONAI_BOARD_NATS_CA_FILE: 'relative' },
    { TROGONAI_BOARD_NATS_INBOX_PREFIX: '_INBOX' },
    { TROGONAI_BOARD_NATS_INBOX_PREFIX: '_INBOX.*' },
    { TROGONAI_BOARD_NATS_TAIL: 'yes' },
  ])
    expect(() => boardNatsConfig({ ...config, ...invalid })).toThrow();
  expect(() => boardNatsConfig({ TROGONAI_BOARD_NATS_TAIL: 'true' })).toThrow();
});

function broker(replies: Record<string, string>[]) {
  let deliver: (err: null, msg: { data: Uint8Array; headers: MsgHdrs }) => void;
  const unsubscribe = vi.fn();
  const publish = vi.fn((_subject: string, _body: Uint8Array, _options: { headers: MsgHdrs; reply: string }) => {
    for (const fields of replies) {
      const h = headers();
      for (const [name, value] of Object.entries(fields)) h.set(name, value);
      deliver(null, { data: new Uint8Array(), headers: h });
    }
  });
  const connection = {
    isClosed: () => false,
    isDraining: () => false,
    status: () => new ReadableStream(),
    subscribe: (_subject: string, options: { callback: typeof deliver }) => {
      deliver = options.callback;
      return { closed: new Promise(() => {}), unsubscribe };
    },
    publish,
  } as unknown as NatsConnection;
  const routes = boardNatsRoutes(connection, boardMethods, { inboxPrefix: '_INBOX.console', tail: true });
  return { connection, nats: { routes, close: async () => {} }, publish, unsubscribe };
}

it('selects the package subject by name only when the Board route is ambiguous', () => {
  const method = board.BoardService.method.getBoard;
  const qualified = 'trogonai.board.v1alpha1.BoardService.GetBoard';
  const current = 'trogonai.board.v1alpha1.GetBoard';
  expect(selectBoardSubject(method, [qualified, current])).toBe(current);
  expect(selectBoardSubject(method, [current, qualified])).toBe(current);
  expect(selectBoardSubject(method, [qualified])).toBeUndefined();
  expect(selectBoardSubject(method, [qualified, 'other.GetBoard'])).toBeUndefined();
});

it('allows only reviewed RPCs and leaves Tail on HTTP until enabled', () => {
  const { connection, nats } = broker([]);
  const unary = boardNatsRoutes(connection, boardMethods, { inboxPrefix: '_INBOX.console', tail: false });
  expect(unary.has(`/${boardServiceName}/GetBoard`)).toBe(true);
  expect(unary.has(`/${boardServiceName}/Tail`)).toBe(false);
  expect(nats.routes.has(`/${boardServiceName}/Tail`)).toBe(true);
  expect(nats.routes.has(`/${boardServiceName}/NarrowHandle`)).toBe(false);
});

async function listen(makeGateway: (origin: string) => ReturnType<typeof boardGateway>) {
  const server = createServer().listen(0, '127.0.0.1');
  await once(server, 'listening');
  onTestFinished(() => {
    server.closeAllConnections();
    server.close();
  });
  const address = server.address();
  if (!address || typeof address === 'string') throw new Error('Expected loopback');
  const baseUrl = `http://127.0.0.1:${address.port}`;
  const gateway = makeGateway(baseUrl);
  server.on('request', (req, res) => {
    if (!gateway.handle(req, res)) res.writeHead(404).end();
  });
  return baseUrl;
}

async function serve(gateway: ReturnType<typeof boardGateway>) {
  const transport = createConnectTransport({
    baseUrl: await listen(() => gateway),
    httpVersion: '1.1',
    useBinaryFormat: true,
    defaultTimeoutMs: 3000,
  });
  return createClient(board.BoardService, transport);
}

const upstream = new URL('http://127.0.0.1:1');
const sameOrigin = () => true;
const echoed = { authorization: 'reflected', 'trailer-authorization': 'reflected', 'Board-Session': 'reflected' };

it('rejects foreign and missing origins before publishing a Board write to NATS', async () => {
  const { nats, publish } = broker([{}]);
  const baseUrl = await listen((origin) =>
    boardGateway({
      upstream,
      nats,
      sameOrigin: consolePageRequest(origin),
      credentials: 'dev-token',
      devToken: 'test',
    }),
  );
  const post = (origin?: string) =>
    fetch(`${baseUrl}/${boardServiceName}/CreateIssue`, {
      method: 'POST',
      headers: { 'content-type': 'application/json', 'connect-protocol-version': '1', ...(origin && { origin }) },
      body: '{}',
    });
  expect((await post('https://foreign.example.test')).status).toBe(403);
  expect((await post()).status).toBe(403);
  expect(publish).not.toHaveBeenCalled();
  expect((await post(baseUrl)).status).toBe(200);
  expect(publish).toHaveBeenCalledOnce();
  expect(publish.mock.calls[0][0]).toBe('trogonai.board.v1alpha1.CreateIssue');
});

it('uses only the admitted identity and strips echoed metadata from responses', async () => {
  const { nats, publish } = broker([echoed]);
  const client = await serve(
    boardGateway({
      upstream,
      nats,
      sameOrigin,
      credentials: 'oidc',
      sessionToken: async () => 'verified',
      verifySession: async () => 'changed',
    }),
  );
  await expect(client.getBoard({}, { headers: { 'trogonai-session': 'stale' } })).rejects.toThrow();
  expect(publish).not.toHaveBeenCalled();
  const seen: Headers[] = [];
  await client.getBoard(
    {},
    {
      headers: {
        authorization: 'untrusted',
        'board-session': 'untrusted',
        cookie: 'untrusted',
        'board-profile': 'untrusted',
      },
      onHeader: (h) => seen.push(h),
      onTrailer: (h) => seen.push(h),
    },
  );
  expect(publish).toHaveBeenCalledOnce();
  const [subject, , { headers: sent, reply }] = publish.mock.calls[0];
  expect(subject).toBe('trogonai.board.v1alpha1.GetBoard');
  expect(reply.startsWith('_INBOX.console.')).toBe(true);
  expect(sent.get('authorization')).toBe('Bearer verified');
  expect(sent.has('board-session') || sent.has('cookie') || sent.has('board-profile')).toBe(false);
  expect(seen).toHaveLength(2);
  for (const h of seen) expect(h.has('authorization') || h.has('board-session')).toBe(false);
});

it('reports a refused session without retrying or exposing error metadata', async () => {
  const { nats, publish } = broker([{ ...echoed, 'Nats-Service-Error-Code': '16' }]);
  const tokens = boardTokenStore();
  vi.spyOn(tokens, 'get').mockReturnValue('verified');
  const forget = vi.spyOn(tokens, 'forget');
  const client = await serve(boardGateway({ upstream, nats, sameOrigin, credentials: 'token-entry', tokens }));
  const failure = await client.getBoard({}).catch(ConnectError.from);
  expect(failure).toBeInstanceOf(ConnectError);
  if (!(failure instanceof ConnectError)) throw new Error('Expected unauthenticated');
  expect(failure.code).toBe(Code.Unauthenticated);
  expect(failure.metadata.get('TrogonAI-Board-State')).toBe('token-required');
  expect(failure.metadata.has('authorization')).toBe(false);
  expect(forget).toHaveBeenCalledOnce();
  expect(publish).toHaveBeenCalledOnce();
});

it('delivers zero-byte items, requires explicit success and sanitizes late errors', async () => {
  const replies: Record<string, string>[] = [echoed, { ...echoed, 'grpc-status': '0' }];
  const { nats, publish, unsubscribe } = broker(replies);
  const client = await serve(
    boardGateway({
      upstream,
      nats,
      sameOrigin,
      credentials: 'trusted-proxy',
      verifySession: async () => 'current',
    }),
  );
  const options = {
    headers: { authorization: 'Bearer a.b.c', 'trogonai-session': 'verified', 'board-session': 'untrusted' },
  };
  const stream = client.tail({}, options)[Symbol.asyncIterator]();
  expect((await stream.next()).done).toBe(false);
  expect((await stream.next()).done).toBe(true);
  expect(publish.mock.calls[0][2].headers.get('board-session')).toBe('verified');
  replies[1] = { ...echoed, 'Nats-Service-Error-Code': '7' };
  const iterator = client.tail({}, options)[Symbol.asyncIterator]();
  expect((await iterator.next()).done).toBe(false);
  const failure = await iterator.next().catch(ConnectError.from);
  if (!(failure instanceof ConnectError)) throw new Error('Expected stream failure');
  expect(failure.code).toBe(Code.PermissionDenied);
  expect(failure.metadata.has('authorization') || failure.metadata.has('board-session')).toBe(false);
  expect(publish.mock.calls.map(([subject]) => subject)).toEqual([
    'trogonai.board.v1alpha1.Tail',
    'trogonai.board.v1alpha1.Tail',
  ]);
  expect(unsubscribe).toHaveBeenCalledTimes(2);
});
