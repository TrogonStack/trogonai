import { readFileSync, readdirSync } from 'node:fs';
import { request, type IncomingMessage, type RequestListener, type ServerResponse } from 'node:http';
import { extname, join } from 'node:path';
import type { Duplex } from 'node:stream';

import { isBoardPath, isDashboardPath } from '../lib/dashboard-path.ts';
import { boardGateway, consolePageRequest, isBoardRequest, type BoardCredentials } from './board-gateway.ts';
import { boardTerminalPath } from './board-terminal.ts';
import { composeAuthentication } from './compose-authentication.ts';
import { checkSession, reportSession, sessionCookie, sessionRoutes } from './console-sign-in.ts';
import { gatewayPath, type gatewayProbe } from './llm-gateway.ts';
import type { localOAuth } from './local-oauth.ts';
import type { ConsoleAuthMode } from './provider-relay.ts';

const callbacks = new Set(['/auth/callback', '/auth/provider/callback']);
const workerPosts = new Set(['/auth/chatgpt/workers', '/auth/chatgpt/worker-access']);
const gets = new Set(['/.well-known/trogonai-authentication', '/auth/config']);
const localPosts = new Set([
  '/auth/chatgpt/ledger',
  '/auth/provider/ledger',
  '/auth/provider/cancel',
  '/auth/chatgpt/status',
  '/auth/chatgpt/connect',
  '/auth/chatgpt/cancel',
  '/auth/chatgpt/disconnect',
  '/auth/chatgpt/test',
  '/auth/chatgpt/models',
]);
const posts = new Set([
  '/auth/login',
  '/auth/logout',
  '/auth/provider/status',
  '/auth/provider/connect',
  '/auth/provider/reconnect',
  '/auth/provider/test',
  '/auth/provider/disconnect',
  '/auth/provider/callback',
  ...[
    'ProviderCredentialService/ListEligibleCredentials',
    'ProviderConnectionStatusService/GetConnectionStatus',
    'ProviderEnrollmentService/EnrollApprovedCredential',
    'ProviderRegistrationService/RegisterConnection',
    'ProviderValidationService/ValidateConnection',
    'ProviderActivationService/ActivateConnection',
    'ProviderRevocationService/RevokeConnection',
    'ProviderSessionService/RunSessionTurn',
  ].map((method) => '/trogonai.model_access.provider_management.v1alpha1.' + method),
]);

const assetTypes = new Map([
  ['.css', 'text/css'],
  ['.js', 'text/javascript'],
  ['.woff2', 'font/woff2'],
]);

const relayMarker = '<meta name="trogonai-provider-backend" content="relay">';
const localMarker = '<meta name="trogonai-local-oauth" content="openrouter">';
const workerMarker = '<meta name="trogonai-worker-access" content="enabled">';
const signInMarker = '<meta name="trogonai-console-sign-in" content="required">';

const proxyMarker = '<meta name="trogonai-console-sign-in" content="trusted-proxy">';

export function matchesProviderPage(page: string, mode: 'relay' | 'local') {
  const relay = page.includes(relayMarker);
  const local = page.includes(localMarker);
  return mode === 'relay' ? relay && !local : mode === 'local' && local && !relay;
}

// Only the static import graph of the login entry may load before sign-in.
// Route chunks are lazy, including settings, setup and the sample backend.
function consoleScripts(dist: string, relay: boolean, board: boolean) {
  const manifest: Record<string, { file: string; imports?: string[] }> = JSON.parse(
    readFileSync(join(dist, '.vite', 'manifest.json'), 'utf8'),
  );
  const scripts = new Set<string>();
  function visit(key: string) {
    const entry = manifest[key];
    if (scripts.has(entry.file)) return;
    scripts.add(entry.file);
    for (const dependency of entry.imports ?? []) visit(dependency);
  }
  visit('index.html');
  const bootstrap = new Set(scripts);
  // The standalone relay exposes only Provider Settings after sign-in.
  if (relay) visit('src/features/provider-settings/provider-settings.tsx');
  // A relay with a Board upstream also exposes the routed app and its Board route chunks after sign-in.
  if (relay && board) {
    visit('src/demo.tsx');
    for (const key of Object.keys(manifest)) if (key.startsWith('src/routes/boards')) visit(key);
  }
  return { bootstrap, scripts };
}

// Snapshot a single production build. Request paths never reach the filesystem.
function settingsFiles(dist: string, local: boolean, compose: boolean, proxy: boolean, board: boolean) {
  const { bootstrap, scripts } = consoleScripts(dist, !local, board);
  const files = new Map<string, { type: string; data: Buffer; protected: boolean }>();
  const html = readFileSync(join(dist, 'index.html'), 'utf8');
  if (
    !html.includes('<head>') ||
    [localMarker, relayMarker, workerMarker, signInMarker, proxyMarker].some((marker) => html.includes(marker))
  ) {
    throw new Error('Expected an unconfigured Console build');
  }
  const page = html.replace(
    '<head>',
    '<head>' +
      (local ? localMarker : relayMarker + (proxy ? proxyMarker : signInMarker)) +
      (compose ? workerMarker + signInMarker : ''),
  );
  const entry = { type: 'text/html; charset=utf-8', data: Buffer.from(page), protected: false };
  files.set('/provider-settings', entry);
  files.set('/provider-settings/', entry);
  const assets = join(dist, 'assets');
  for (const file of readdirSync(assets, { withFileTypes: true })) {
    const type = assetTypes.get(extname(file.name));
    if (!type || !file.isFile()) continue;
    const protectedScript = type === 'text/javascript' && !bootstrap.has('assets/' + file.name);
    if (protectedScript && !compose && !scripts.has('assets/' + file.name)) continue;
    files.set('/assets/' + file.name, {
      type,
      data: readFileSync(join(assets, file.name)),
      protected: protectedScript,
    });
  }
  return files;
}

// The relay holds the direct sign-in session and the person's verified ID token. Only this server asks for the
// token, over loopback, with just the browser's cookie and the Console origin. The path is on no browser allowlist.
const boardCredentialPath = '/internal/board-credential';
const maxCredentialBytes = 16 * 1024;

function relayBoardToken(relayPort: number, origin: string) {
  return async (req: IncomingMessage) => {
    // A missing, duplicated or malformed session cookie is no session.
    const cookie = sessionCookie(req.headers.cookie);
    if (req.headersDistinct.cookie?.length !== 1 || !cookie) return undefined;
    const reply = await fetch('http://127.0.0.1:' + relayPort + boardCredentialPath, {
      method: 'POST',
      headers: { Origin: origin, Cookie: cookie },
      signal: AbortSignal.timeout(5_000),
      redirect: 'manual',
    });
    if (reply.status !== 200) {
      await reply.body?.cancel();
      if (reply.status === 401 || reply.status === 403) return undefined;
      throw new Error('The relay did not release a Board credential.');
    }
    const body = await reply.text();
    if (body.length > maxCredentialBytes) throw new Error('The relay credential is too large.');
    const { token } = JSON.parse(body) as { token?: unknown };
    if (typeof token === 'string' && /^[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+$/.test(token)) return token;
    throw new Error('The relay returned an unusable Board credential.');
  };
}

const forwarded = [
  'accept',
  'origin',
  'content-type',
  'content-length',
  'connect-protocol-version',
  'connect-timeout-ms',
];

function proxyAuthorization(req: IncomingMessage) {
  const values = req.headersDistinct.authorization;
  if (values?.length === 1 && /^Bearer [A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+$/i.test(values[0])) {
    return values[0];
  }
}

// Private chunks need the same verified session as the page, even on a direct asset request.
async function proxyAssetStatus(req: IncomingMessage, port: number) {
  const authorization = proxyAuthorization(req);
  if (!authorization) return 401;
  try {
    const reply = await fetch('http://127.0.0.1:' + port + '/auth/session', {
      headers: { authorization },
      signal: AbortSignal.timeout(10_000),
      redirect: 'manual',
    });
    await reply.body?.cancel();
    if (reply.status === 401 || reply.status === 403) return reply.status;
    return reply.status === 200 && reply.headers.get('content-type')?.split(';', 1)[0] === 'application/json'
      ? 204
      : 503;
  } catch {
    return 503;
  }
}

function forward(req: IncomingMessage, res: ServerResponse, port: number, credentials: ConsoleAuthMode | 'none') {
  const headers: Record<string, string> = {};
  for (const name of forwarded) {
    const values = req.headersDistinct[name];
    if (!values) continue;
    if (values.length !== 1) return res.writeHead(400).end();
    headers[name] = values[0];
  }

  if (credentials === 'oidc') {
    const cookies = req.headersDistinct.cookie;
    if (cookies && cookies.length !== 1) return res.writeHead(400).end();
    if (cookies) headers.cookie = cookies[0];
  } else if (credentials === 'trusted-proxy') {
    // Only the Rust relay verifies the signature and authorizes the subject.
    const authorization = proxyAuthorization(req);
    if (!authorization) return res.writeHead(401).end();
    headers.authorization = authorization;
    const tags = req.headersDistinct['trogonai-session'];
    if (req.method === 'POST' && tags) {
      if (tags.length !== 1 || !/^[A-Za-z0-9_-]+$/.test(tags[0])) {
        return res.writeHead(409, { 'TrogonAI-Session': 'mismatch' }).end();
      }
      headers['trogonai-session'] = tags[0];
    }
    if (req.url?.split('?', 1)[0] === '/auth/provider/callback') {
      const bindings = (req.headers.cookie ?? '')
        .split(';')
        .map((pair) => pair.trim())
        .filter((pair) => pair.startsWith('__Host-trogon_connector_oauth='));
      if (bindings.length > 1) return res.writeHead(400).end();
      if (bindings.length) headers.cookie = bindings[0];
    }
  }

  const upstream = request({
    host: '127.0.0.1',
    port,
    method: req.method,
    path: req.url,
    headers,
    agent: false,
    signal: AbortSignal.timeout(req.url === '/auth/provider/test' ? 85_000 : 75_000),
  });
  const fail = () => {
    if (res.headersSent) res.destroy();
    else res.writeHead(502).end();
  };
  req.once('error', () => upstream.destroy());
  res.once('close', () => upstream.destroy());
  upstream.once('error', fail);
  upstream.once('response', (reply) => {
    reply.once('error', fail);
    for (const name of ['content-type', 'location', 'set-cookie']) {
      if (name === 'set-cookie' && credentials === 'none') continue;
      const value = reply.headers[name];
      if (value !== undefined) res.setHeader(name, value);
    }
    if (
      credentials === 'trusted-proxy' &&
      reply.statusCode === 409 &&
      reply.headers['trogonai-session'] === 'mismatch'
    ) {
      res.setHeader('TrogonAI-Session', 'mismatch');
    }
    res.writeHead(reply.statusCode ?? 502);
    reply.pipe(res);
  });
  req.pipe(upstream);
}

type Backend =
  | {
      relayPort: number;
      authMode?: ConsoleAuthMode;
      boardUpstream?: URL;
      boardTerminalUpstream?: URL;
      // Direct sign-in only: lets a signed-in person open the Board terminal on a sandbox session minted server side.
      sandboxApiKey?: string;
    }
  | {
      localOAuth: Pick<ReturnType<typeof localOAuth>, 'handle' | 'session'>;
      gateway?: string;
      composeIssuer?: unknown;
      probe?: ReturnType<typeof gatewayProbe>;
      // Only the Compose Console renders the Board routes, so only it forwards Board calls.
      board?: ReturnType<typeof boardGateway>;
    };

export type UpgradeHandler = (req: IncomingMessage, socket: Duplex, head: Buffer) => void;

// The listener also carries `upgrade`, which the server entry attaches to the HTTPS server's `upgrade` event.
// It claims only the Board terminal WebSocket and refuses every other upgrade.
export function providerConsole(
  options: { dist: string; origin: string } & Backend,
): RequestListener & { upgrade: UpgradeHandler } {
  const { origin, dist } = options;
  const url = new URL(origin);
  const proxy = 'relayPort' in options && options.authMode === 'trusted-proxy';
  if (
    url.protocol !== 'https:' ||
    url.origin !== origin ||
    (!proxy && !['localhost', '127.0.0.1'].includes(url.hostname))
  ) {
    throw new Error('Expected a canonical HTTPS origin, restricted to loopback for direct sign-in');
  }
  if ('relayPort' in options) {
    const { relayPort } = options;
    if (!Number.isInteger(relayPort) || relayPort < 1 || relayPort > 65535 || relayPort === Number(url.port || 443)) {
      throw new Error('Expected a separate loopback relay port');
    }
  }
  const local = 'localOAuth' in options;
  if (local === 'relayPort' in options) throw new Error('Expected exactly one Console backend');
  const compose = local && !!options.gateway;
  const discovery = compose ? composeAuthentication(origin, options.composeIssuer) : undefined;
  // The relay serves Board pages only when it can forward Board calls.
  const boardPages = !local && options.boardUpstream !== undefined;
  const files = settingsFiles(dist, local, compose, proxy, boardPages);
  const session = local
    ? options.localOAuth.session
    : (req: IncomingMessage) =>
        checkSession(req, (cookie, signal) =>
          fetch('http://127.0.0.1:' + options.relayPort + '/auth/session', {
            method: 'POST',
            headers: { Origin: origin, Cookie: cookie },
            signal,
            redirect: 'manual',
          }),
        );
  const board = local
    ? compose
      ? options.board
      : undefined
    : boardGateway({
        upstream: options.boardUpstream,
        terminalUpstream: options.boardTerminalUpstream,
        credentials: (proxy ? 'trusted-proxy' : 'oidc') satisfies BoardCredentials,
        sessionToken: proxy ? undefined : relayBoardToken(options.relayPort, origin),
        sandboxApiKey: proxy ? undefined : options.sandboxApiKey,
        sameOrigin: consolePageRequest(origin),
      });
  const listener: RequestListener = async (req, res) => {
    res.setHeader('Cache-Control', 'no-store');
    res.setHeader('X-Content-Type-Options', 'nosniff');
    res.setHeader('Referrer-Policy', 'no-referrer');
    if (
      (req.socket.remoteAddress !== '127.0.0.1' &&
        !(local && options.gateway && req.socket.remoteAddress === options.gateway)) ||
      req.headersDistinct.host?.length !== 1 ||
      req.headers.host !== url.host
    ) {
      return res.writeHead(403).end();
    }
    const target = req.url ?? '';
    const path = target.split('?', 1)[0];
    if (board && isBoardRequest(target)) {
      // The local Board token belongs to the server, so only a signed-in Console session may spend it.
      if (local) {
        const status = (await session(req)).status;
        if (status !== 204) return res.writeHead(status).end();
      }
      // The token route exists only for local token entry; every other gateway leaves it unhandled.
      if (!board.handle(req, res)) res.writeHead(404).end();
      return;
    }
    if (discovery !== undefined && req.method === 'GET' && gets.has(path)) {
      return res.writeHead(200, { 'Content-Type': 'application/json' }).end(discovery);
    }
    // Keep the local entry point on the same authenticated Console. Never forward a return URL.
    if (compose && path === '/' && (req.method === 'GET' || req.method === 'HEAD')) {
      return res.writeHead(303, { Location: '/provider-settings?view=personal' }).end();
    }
    const read = req.method === 'GET' || req.method === 'HEAD';
    const dashboard = compose && read && isDashboardPath(path);
    // Like Provider Settings, a relay Board page signs in in place; its route chunks stay protected.
    const boardPage = boardPages && read && isBoardPath(path);
    const file = read ? files.get(dashboard || boardPage ? '/provider-settings' : path) : undefined;
    const listener = compose && path === gatewayPath;
    if (listener) {
      if (req.method !== 'GET') return res.writeHead(405, { Allow: 'GET' }).end();
      if (target !== gatewayPath) return res.writeHead(400).end();
      if (
        (req.headers.origin !== undefined && req.headers.origin !== origin) ||
        (req.headers['sec-fetch-site'] !== undefined && req.headers['sec-fetch-site'] !== 'same-origin')
      )
        return res.writeHead(403).end();
    }
    if (dashboard || file?.protected || listener) {
      const status = proxy ? await proxyAssetStatus(req, options.relayPort) : (await session(req)).status;
      if (dashboard && (status === 401 || status === 403)) {
        // A validated path fragment stays in this tab and never enters the OIDC flow.
        return res.writeHead(303, { Location: '/provider-settings?view=personal#' + path }).end();
      }
      if (status !== 204) return res.writeHead(status).end();
      if (listener && options.probe) {
        const summary = await options.probe();
        return res.writeHead(200, { 'Content-Type': 'application/json' }).end(JSON.stringify(summary));
      }
    }
    if (file) {
      // A no-referrer document would send Origin: null on form submissions.
      res.setHeader('Referrer-Policy', 'same-origin');
      res.setHeader('Content-Security-Policy', "frame-ancestors 'none'; base-uri 'none'; object-src 'none'");
      return res.writeHead(200, { 'Content-Type': file.type }).end(file.data);
    }
    if (proxy && (path === '/auth/login' || path === '/auth/logout' || path === '/auth/callback')) {
      return res.writeHead(404).end();
    }
    const admitted =
      posts.has(target) ||
      (local && localPosts.has(target)) ||
      (compose && workerPosts.has(target)) ||
      (((!local && !proxy) || compose) && target === '/auth/session');
    if (req.method === 'POST' && admitted) {
      if (req.headersDistinct.origin?.length !== 1 || req.headers.origin !== origin) return res.writeHead(403).end();
    } else if (
      req.method !== 'GET' ||
      (!callbacks.has(path) && !gets.has(path) && !(proxy && target === '/auth/session'))
    ) {
      return res.writeHead(404).end();
    }
    if (local) {
      if (compose && sessionRoutes.has(path)) return options.localOAuth.handle(req, res);
      if (
        (!path.startsWith('/auth/provider/') && !path.startsWith('/auth/chatgpt/')) ||
        path === '/auth/provider/reconnect' ||
        path === '/auth/provider/test'
      )
        return res.writeHead(404).end();
      return options.localOAuth.handle(req, res);
    }
    if (!proxy && target === '/auth/session') {
      if (req.headers['transfer-encoding'] || (req.headers['content-length'] ?? '0') !== '0')
        return res.writeHead(400).end();
      return reportSession(res, await session(req));
    }
    forward(req, res, options.relayPort, gets.has(path) ? 'none' : proxy ? 'trusted-proxy' : 'oidc');
  };
  const upgrade: UpgradeHandler = (req, socket, head) => {
    const refuse = (status: string) => {
      socket.once('error', () => socket.destroy());
      socket.end(`HTTP/1.1 ${status}\r\nConnection: close\r\nContent-Length: 0\r\n\r\n`);
    };
    if (
      (req.socket.remoteAddress !== '127.0.0.1' &&
        !(local && options.gateway && req.socket.remoteAddress === options.gateway)) ||
      req.headersDistinct.host?.length !== 1 ||
      req.headers.host !== url.host
    ) {
      return refuse('403 Forbidden');
    }
    if (!board || req.url !== boardTerminalPath) return refuse('404 Not Found');
    if (!local) return void board.upgrade(req, socket, head);
    // The local Board token belongs to the server, so only a signed-in Console session may open a terminal.
    socket.once('error', () => socket.destroy());
    void session(req).then(
      ({ status }) => {
        if (socket.destroyed) return;
        if (status !== 204) return refuse(status === 503 ? '503 Service Unavailable' : '401 Unauthorized');
        board.upgrade(req, socket, head);
      },
      () => refuse('503 Service Unavailable'),
    );
  };
  return Object.assign(listener, { upgrade });
}
