import { once } from 'node:events';
import { createServer } from 'node:http';
import type { AddressInfo } from 'node:net';

import type { WsFrame } from '@trogonai/sandbox-ws-client';
import { WebSocketServer } from 'ws';

export interface FakeGateway {
  wss: WebSocketServer;
  wsUrl: string;
  httpUrl: string;
  originalFetch: typeof fetch;
}

function send(socket: import('ws').WebSocket, frame: WsFrame): void {
  socket.send(JSON.stringify(frame));
}

/**
 * Spins up a real `ws` WebSocketServer (mirroring the @trogonai/sandbox-ws-client test
 * pattern) and stubs `global.fetch` to satisfy `SandboxWsClient.connect()`'s
 * HTTP session-creation POST to `${gatewayHttpUrl}/v1/sessions`, so the CLI
 * can drive a full `SandboxWsClient.connect()` -> WS round trip in-process.
 */
export function startFakeGateway(): Promise<FakeGateway> {
  return new Promise((resolve) => {
    const wss = new WebSocketServer({ port: 0, host: '127.0.0.1' });
    wss.on('listening', () => {
      const { port } = wss.address() as AddressInfo;
      const wsUrl = `ws://127.0.0.1:${port}`;
      const httpUrl = `http://127.0.0.1:${port}`;
      const originalFetch = globalThis.fetch;
      globalThis.fetch = (async (url: string) => {
        if (String(url).endsWith('/v1/sessions')) {
          return new Response(JSON.stringify({ token: 'test-token', expires_at: 9999999999 }), { status: 201 });
        }
        throw new Error(`unexpected fetch in test: ${url}`);
      }) as unknown as typeof fetch;
      resolve({ wss, wsUrl, httpUrl, originalFetch });
    });
  });
}

export function stopFakeGateway(gateway: FakeGateway): Promise<void> {
  globalThis.fetch = gateway.originalFetch;
  return new Promise((resolve) => {
    gateway.wss.close(() => resolve());
  });
}

export function onRequest(
  gateway: FakeGateway,
  tool: string,
  handler: (frame: Extract<WsFrame, { kind: 'request' }>, socket: import('ws').WebSocket) => void,
): void {
  gateway.wss.on('connection', (socket) => {
    socket.on('message', (raw) => {
      const frame = JSON.parse(String(raw)) as WsFrame;
      if (frame.kind === 'request' && frame.tool === tool) {
        handler(frame, socket);
      }
    });
  });
}

export function sendResult(socket: import('ws').WebSocket, id: string, result: unknown): void {
  send(socket, { kind: 'response', id, result });
}

export function baseArgv(gateway: FakeGateway, extra: string[]): string[] {
  return [
    'node',
    'sandbox',
    '--gateway-http',
    gateway.httpUrl,
    '--gateway-ws',
    gateway.wsUrl,
    '--api-key',
    'test-key',
    '--tenant',
    'tenant-a',
    ...extra,
  ];
}

export const statusFixtureCredential = 'fixture-api-credential';
export const statusFixtureToken = 'fixture-session-token';
export const statusFixtureTenant = 'fixture-tenant';

export async function startStatusGateway(
  options: {
    result?: unknown;
    error?: { code: string; message: string };
    sessionStatus?: number;
  } = {},
) {
  const requests: { method: string | undefined; url: string | undefined; authenticated: boolean }[] = [];
  const frames: Extract<WsFrame, { kind: 'request' }>[] = [];
  const server = createServer((request, response) => {
    requests.push({
      method: request.method,
      url: request.url,
      authenticated: request.headers['x-sandbox-api-key'] === statusFixtureCredential,
    });
    response.setHeader('content-type', 'application/json');
    response.statusCode = options.sessionStatus ?? 201;
    response.end(
      JSON.stringify(
        response.statusCode === 201
          ? { token: statusFixtureToken, expires_at: 9999999999 }
          : { error: `${statusFixtureCredential} ${statusFixtureToken} ${statusFixtureTenant}` },
      ),
    );
  });
  const wss = new WebSocketServer({ server });
  let markClosed: (() => void) | undefined;
  const closed = new Promise<void>((resolve) => {
    markClosed = resolve;
  });
  wss.on('connection', (socket) => {
    socket.once('close', () => markClosed?.());
    socket.on('message', (raw) => {
      const frame = JSON.parse(String(raw)) as WsFrame;
      if (frame.kind !== 'request') return;
      frames.push(frame);
      const reply: WsFrame =
        options.error === undefined
          ? {
              kind: 'response',
              id: frame.id,
              result: Object.hasOwn(options, 'result') ? options.result : { providers: [] },
            }
          : { kind: 'response', id: frame.id, error: options.error };
      socket.send(JSON.stringify(reply));
    });
  });
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
  const address = server.address();
  if (address === null || typeof address === 'string') throw new Error('missing fixture address');
  const httpUrl = `http://127.0.0.1:${address.port}`;
  const wsUrl = `ws://127.0.0.1:${address.port}`;
  return {
    httpUrl,
    wsUrl,
    profile: { gatewayHttp: httpUrl, gatewayWs: wsUrl, apiKey: statusFixtureCredential, tenant: statusFixtureTenant },
    requests,
    frames,
    closed,
    async [Symbol.asyncDispose]() {
      for (const socket of wss.clients) socket.terminate();
      await new Promise<void>((resolve) => wss.close(() => resolve()));
      server.closeAllConnections();
      await new Promise<void>((resolve) => server.close(() => resolve()));
    },
  };
}

export type StatusGateway = Awaited<ReturnType<typeof startStatusGateway>>;
