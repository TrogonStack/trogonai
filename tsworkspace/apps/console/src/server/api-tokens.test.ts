import { once } from 'node:events';
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import {
  createServer,
  request,
  type IncomingHttpHeaders,
  type OutgoingHttpHeaders,
  type RequestListener,
} from 'node:http';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

import { afterEach, beforeEach, expect, it } from 'vitest';

import { boardServiceName } from './board-gateway';
import { providerConsole } from './provider-console';
import { consoleListener } from './provider-relay';
import { workflowService } from './workflow-gateway';

const origin = 'https://console.example';
const cookie = '__Host-trogon_console=' + 'A'.repeat(43);
const connector = '__Host-trogon_connector_oauth=callback';
const sessionToken = 'cookie.person.token';
const authorization = 'Bearer token.person.token';
const boardRpc = `/${boardServiceName}/ListIssues`;
const boardRest = '/board/v1alpha1/boards/brd-1/threads/t-1/live-run';
const relayRpc =
  '/trogonai.model_access.provider_management.v1alpha1.ProviderCredentialService/ListEligibleCredentials';
const natsRpc = '/trogonai.nats.administration.v1alpha1.NatsAdministrationService/GetEnvironmentInventory';
const workflowRpc = `/${workflowService}/ListWorkflows`;
const unusable = [
  '',
  'Bearer',
  'Basic dXNlcjpwYXNz',
  'Bearer opaque',
  `${authorization}, ${authorization}`,
  [authorization, authorization],
];

type Seen = { url?: string; headers: IncomingHttpHeaders };

const servers = new Set<ReturnType<typeof createServer>>();
let dist: string;

beforeEach(() => {
  dist = mkdtempSync(join(tmpdir(), 'console-api-tokens-'));
  mkdirSync(join(dist, 'assets'));
  mkdirSync(join(dist, '.vite'));
  writeFileSync(join(dist, 'index.html'), '<head></head><main>Settings</main>');
  writeFileSync(join(dist, 'assets', 'index-test.js'), 'export {}');
  writeFileSync(join(dist, 'assets', 'settings-test.js'), 'export {}');
  writeFileSync(
    join(dist, '.vite', 'manifest.json'),
    JSON.stringify({
      'index.html': { file: 'assets/index-test.js' },
      'src/features/provider-settings/provider-settings.tsx': { file: 'assets/settings-test.js' },
      'src/board-console.tsx': { file: 'assets/board-entry-test.js' },
      'src/routes/nats-administration.index.tsx': { file: 'assets/nats-administration-test.js' },
    }),
  );
});

afterEach(() => {
  for (const server of servers) {
    server.close();
    server.closeAllConnections();
  }
  servers.clear();
  rmSync(dist, { recursive: true, force: true });
});

async function listen(server: ReturnType<typeof createServer>) {
  servers.add(server.listen(0, '127.0.0.1'));
  await once(server, 'listening');
  const address = server.address();
  if (!address || typeof address === 'string') throw new Error('Expected loopback');
  return address.port;
}

async function backend(reply: RequestListener) {
  const calls: Seen[] = [];
  const port = await listen(
    createServer((req, res) => {
      calls.push({ url: req.url, headers: req.headers });
      req.resume();
      reply(req, res);
    }),
  );
  return { calls, port };
}

// The relay always releases the cookie person's token here, so any Board call that carries it acted as that person.
async function consoleWith(apiTokens: boolean) {
  const relay = await backend((req, res) => {
    if (req.url === '/internal/board-credential')
      return res.writeHead(200, { 'Content-Type': 'application/json' }).end(JSON.stringify({ token: sessionToken }));
    if (req.url === '/auth/session') return res.writeHead(204, { 'x-trogonai-session-seconds': '300' }).end();
    res.writeHead(200).end();
  });
  const board = await backend((_, res) => res.writeHead(200, { 'Content-Type': 'application/json' }).end('{}'));
  const other = await backend((_, res) => res.writeHead(200, { 'Content-Type': 'application/proto' }).end());
  const handler = providerConsole({
    features: new Set(['provider-settings', 'board', 'workflows', 'nats-administration']),
    dist,
    origin,
    relayPort: relay.port,
    natsAdministrationPort: other.port,
    authMode: 'direct-oidc',
    apiTokens,
    boardUpstream: new URL(`http://127.0.0.1:${board.port}`),
    workflowUpstream: `http://127.0.0.1:${other.port}`,
  });
  const server = createServer(handler);
  server.on('upgrade', handler.upgrade);
  const port = await listen(server);
  const call = async (method: string, path: string, headers: OutgoingHttpHeaders = {}) => {
    const req = request({ host: '127.0.0.1', port, method, path, headers: { host: 'console.example', ...headers } });
    req.end();
    const [reply] = await once(req, 'response');
    reply.resume();
    return { status: reply.statusCode as number, headers: reply.headers as IncomingHttpHeaders };
  };
  return { relay, board, other, call };
}

it('sends the bearer of an API client to Board and the relay without a cookie or an Origin', async () => {
  const { relay, board, call } = await consoleWith(true);
  for (const path of [boardRpc, boardRest]) {
    expect((await call('POST', path, { authorization })).status).toBe(200);
    expect(board.calls.pop()?.headers.authorization).toBe(authorization);
  }
  expect(relay.calls).toHaveLength(0);
  expect((await call('POST', relayRpc, { authorization })).status).toBe(200);
  expect(relay.calls).toHaveLength(1);
  expect(relay.calls[0].headers).toMatchObject({ authorization });
  expect(relay.calls[0].headers.origin).toBeUndefined();
});

it('acts only as the token holder when a request also carries a signed-in cookie', async () => {
  const { relay, board, call } = await consoleWith(true);
  const both = { origin, authorization, cookie: `${cookie}; ${connector}` };
  expect((await call('POST', boardRpc, both)).status).toBe(200);
  expect(board.calls[0].headers.authorization).toBe(authorization);
  expect(board.calls[0].headers.cookie).toBeUndefined();
  expect(relay.calls).toHaveLength(0);
  for (const path of [relayRpc, '/auth/provider/status']) {
    expect((await call('POST', path, both)).status).toBe(200);
    expect(relay.calls.at(-1)?.headers).toMatchObject({ authorization });
    expect(relay.calls.at(-1)?.headers.cookie).toBeUndefined();
  }
  expect((await call('POST', '/auth/provider/callback', both)).status).toBe(200);
  expect(relay.calls.at(-1)?.headers).toMatchObject({ authorization, cookie: connector });
});

it('refuses an unusable Authorization header instead of using the cookie', async () => {
  const { relay, board, call } = await consoleWith(true);
  for (const value of unusable) {
    for (const path of [boardRpc, boardRest, relayRpc, '/auth/provider/status']) {
      const reply = await call('POST', path, { origin, cookie, Authorization: value });
      expect(reply.status, `${path} ${value}`).toBe(401);
      expect(reply.headers['set-cookie']).toBeUndefined();
    }
  }
  expect(relay.calls).toHaveLength(0);
  expect(board.calls).toHaveLength(0);
});

it('keeps sign-in, pages, Workflows and NATS Administration to the cookie session', async () => {
  const { relay, board, other, call } = await consoleWith(true);
  for (const value of [authorization, 'Bearer opaque']) {
    const headers = { origin, cookie, authorization: value };
    for (const [method, path] of [
      ['POST', '/auth/login'],
      ['POST', '/auth/logout'],
      ['POST', '/auth/session'],
      ['GET', '/auth/callback?code=c&state=s'],
      ['GET', '/board/status'],
      ['GET', '/api/capabilities'],
      ['GET', '/assets/settings-test.js'],
      ['POST', workflowRpc],
      ['POST', natsRpc],
    ]) {
      const reply = await call(method, path, headers);
      expect(reply.status, path).toBe(401);
      expect(reply.headers['set-cookie']).toBeUndefined();
      expect(reply.headers['trogonai-session']).toBeUndefined();
    }
  }
  for (const { calls } of [relay, board, other]) expect(calls).toHaveLength(0);
  expect((await call('POST', '/auth/session', { origin, cookie })).status).toBe(204);
  expect((await call('GET', '/board/status', { cookie })).status).toBe(200);
});

it('never opens a terminal for a bearer it has not verified', async () => {
  const { relay, call } = await consoleWith(true);
  const upgrade = {
    origin,
    cookie,
    connection: 'Upgrade',
    upgrade: 'websocket',
    'sec-websocket-key': Buffer.from('api-tokens-test-key').toString('base64'),
    'sec-websocket-version': '13',
  };
  expect((await call('GET', '/v1/ws', { ...upgrade, authorization })).status).toBe(401);
  expect(relay.calls).toHaveLength(0);
});

it('still requires the Console origin and session of a cookie request', async () => {
  const { board, call } = await consoleWith(true);
  for (const path of [boardRpc, relayRpc]) {
    expect((await call('POST', path, { cookie })).status).toBe(403);
    // A token does not excuse a page of another site.
    for (const headers of [
      { origin: 'https://other.example', cookie, authorization },
      { origin: 'null', authorization },
    ]) {
      expect((await call('POST', path, headers)).status).toBe(403);
    }
  }
  expect((await call('POST', boardRpc, { authorization, 'sec-fetch-site': 'cross-site' })).status).toBe(403);
  expect(board.calls).toHaveLength(0);
  const { status } = await call('POST', boardRpc, { origin, cookie });
  expect(status).toBe(200);
  expect(board.calls[0].headers.authorization).toBe(`Bearer ${sessionToken}`);
});

it('refuses a page session tag beside a token, because the tag names the cookie session', async () => {
  const { relay, board, call } = await consoleWith(true);
  const reply = await call('POST', boardRpc, { origin, cookie, authorization, 'trogonai-session': 'page' });
  expect(reply).toMatchObject({ status: 409, headers: { 'trogonai-session': 'mismatch' } });
  expect(relay.calls).toHaveLength(0);
  expect(board.calls).toHaveLength(0);
});

it('drops Authorization while API tokens are off', async () => {
  const { relay, board, call } = await consoleWith(false);
  for (const value of [authorization, 'Bearer opaque']) {
    const headers = { origin, cookie, authorization: value };
    expect((await call('POST', boardRpc, headers)).status).toBe(200);
    expect(board.calls.at(-1)?.headers.authorization).toBe(`Bearer ${sessionToken}`);
    expect((await call('POST', relayRpc, headers)).status).toBe(200);
    expect(relay.calls.at(-1)?.headers.authorization).toBeUndefined();
    expect(relay.calls.at(-1)?.headers.cookie).toBe(cookie);
    expect((await call('POST', boardRpc, { origin, authorization: value })).status).toBe(401);
    expect((await call('POST', boardRpc, { authorization: value })).status).toBe(403);
    expect((await call('POST', relayRpc, { authorization: value })).status).toBe(403);
  }
});

it('turns API tokens on only for hosted direct sign-in and only with an exact value', () => {
  const env = {
    TROGONAI_PROVIDER_RELAY_PORT: '8316',
    TROGONAI_CONSOLE_LISTEN_PORT: '8443',
    TROGONAI_CONSOLE_AUTH_MODE: 'direct-oidc',
  };
  const apiTokens = (value?: string) =>
    consoleListener(origin, { ...env, TROGONAI_CONSOLE_API_TOKENS: value }).apiTokens;
  expect(apiTokens('true')).toBe(true);
  for (const off of [undefined, 'false']) expect(apiTokens(off)).toBeUndefined();
  for (const invalid of ['', '1', 'TRUE', 'yes']) {
    expect(() => apiTokens(invalid)).toThrow('TROGONAI_CONSOLE_API_TOKENS');
  }
  for (const [mode, publicOrigin] of [
    ['oidc', 'https://localhost:8443'],
    ['trusted-proxy', origin],
  ]) {
    const other = { TROGONAI_PROVIDER_RELAY_PORT: '8316', TROGONAI_CONSOLE_AUTH_MODE: mode };
    expect(() => consoleListener(publicOrigin, { ...other, TROGONAI_CONSOLE_API_TOKENS: 'true' })).toThrow(
      'TROGONAI_CONSOLE_API_TOKENS',
    );
  }
  expect(() => providerConsole({ dist, origin, relayPort: 8316, authMode: 'trusted-proxy', apiTokens: true })).toThrow(
    'direct-oidc',
  );
});
