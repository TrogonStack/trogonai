import { readFileSync, readdirSync } from 'node:fs';
import { request, type IncomingMessage, type ServerResponse } from 'node:http';
import { extname, join } from 'node:path';
import type { Duplex } from 'node:stream';
import { TLSSocket } from 'node:tls';

import { capabilitiesPath, dashboardFeature, type DashboardFeature } from '../lib/dashboard-features.ts';
import { isBoardPath } from '../lib/dashboard-path.ts';
import {
  boardGateway,
  boardStatusPath,
  consolePageRequest,
  isBoardRequest,
  type BoardCredentials,
  type SessionCheck,
} from './board-gateway.ts';
import type { BoardNats } from './board-nats-config.ts';
import { boardTerminalTarget } from './board-terminal.ts';
import { composeAuthentication } from './compose-authentication.ts';
import {
  headerValues,
  matchesHost,
  withConsoleHealth,
  type ConsoleRequest,
  type ConsoleResponse,
} from './console-http.ts';
import {
  checkSession,
  namesAnotherSession,
  reportSession,
  requestCookie,
  sessionRoutes,
  sessionTag,
} from './console-sign-in.ts';
import { consoleFeatures } from './dashboard-features.ts';
import { isSchedulerRequest, operatorGuard, type HostedScheduler } from './hosted-scheduler.ts';
import { gatewayPath, type gatewayProbe } from './llm-gateway.ts';
import type { localOAuth } from './local-oauth.ts';
import { consoleOrigin, type ConsoleAuthMode } from './provider-relay.ts';
import { forwardWorkflow, workflowPaths, workflowPort } from './workflow-gateway.ts';

const callbacks = new Set(['/auth/callback', '/auth/provider/callback']);
const workerPosts = new Set(['/auth/chatgpt/workers', '/auth/chatgpt/worker-access']);
const gets = new Set(['/.well-known/trogonai-authentication', '/auth/config']);
const historyPosts = new Set(['/auth/chatgpt/ledger', '/auth/provider/ledger']);
const localPosts = new Set([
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
  '/trogonai.nats.administration.v1alpha1.NatsAdministrationService/GetEnvironmentInventory',
]);
const natsAdministrationPath =
  '/trogonai.nats.administration.v1alpha1.NatsAdministrationService/GetEnvironmentInventory';

const assetTypes = new Map([
  ['.css', 'text/css'],
  ['.js', 'text/javascript'],
  ['.woff2', 'font/woff2'],
]);

const relayMarker = '<meta name="trogonai-provider-backend" content="relay">';
const localMarker = '<meta name="trogonai-local-oauth" content="openrouter">';
const workerMarker = '<meta name="trogonai-worker-access" content="enabled">';
const signInMarker = '<meta name="trogonai-console-sign-in" content="required">';

const schedulerMarker = '<meta name="trogonai-scheduler" content="service">';

const proxyMarker = '<meta name="trogonai-console-sign-in" content="trusted-proxy">';

export function matchesProviderPage(page: string, mode: 'relay' | 'local') {
  const relay = page.includes(relayMarker);
  const local = page.includes(localMarker);
  return mode === 'relay' ? relay && !local : mode === 'local' && local && !relay;
}

// Sign-in and the page act for the cookie session. Workflows and NATS Administration verify only that session's person.
function cookieOnly(target: string) {
  return (
    sessionRoutes.has(target.split('?', 1)[0]) ||
    target === boardStatusPath ||
    target === natsAdministrationPath ||
    workflowPaths.has(target)
  );
}

// Only the static import graph of the login entry may load before sign-in.
// Route chunks are lazy, including settings, setup and the sample backend.
const featureEntries: Partial<Record<DashboardFeature, string[]>> = {
  board: ['src/board-console.tsx'],
  workflows: ['src/board-console.tsx'],
  'provider-settings': ['src/features/provider-settings/provider-settings.tsx'],
  gateway: ['src/features/gateway-dashboard/gateway-dashboard.tsx'],
  setup: ['src/features/gateway-dashboard/account-launcher.tsx'],
  'worker-access': ['src/features/provider-settings/worker-access.tsx'],
  'request-history': [
    'src/features/provider-settings/event-ledger.tsx',
    'src/features/provider-settings/request-traces.tsx',
  ],
  'nats-administration': ['src/routes/nats-administration.index.tsx'],
  'sample-dashboard': ['src/demo.tsx'],
};

function consoleScripts(dist: string, features: ReadonlySet<DashboardFeature>) {
  const manifest: Record<string, { file: string; imports?: string[]; dynamicImports?: string[] }> = JSON.parse(
    readFileSync(join(dist, '.vite', 'manifest.json'), 'utf8'),
  );
  const scripts = new Set<string>();
  function visit(key: string) {
    const entry = manifest[key];
    if (!entry) throw new Error('Missing Console build entry: ' + key);
    if (scripts.has(entry.file)) return;
    scripts.add(entry.file);
    for (const dependency of entry.imports ?? []) visit(dependency);
  }
  visit('index.html');
  const bootstrap = new Set(scripts);
  for (const feature of features) {
    for (const entry of featureEntries[feature] ?? []) visit(entry);
  }
  // The router splits each page into its own lazy chunk. The Board Console shares the router, so the chunk that
  // imports the pages belongs to neither entry, and only a page's own name says which feature it is part of.
  if (features.has('sample-dashboard')) {
    const separate = ['src/routes/boards', 'src/routes/workflows'];
    for (const key of Object.keys(manifest)) {
      if (key.startsWith('src/routes/') && !separate.some((prefix) => key.startsWith(prefix))) visit(key);
    }
  }
  // Board routes are lazy and are only exposed when the Board feature is enabled.
  if (features.has('board')) {
    for (const key of Object.keys(manifest)) if (key.startsWith('src/routes/boards')) visit(key);
  }
  if (features.has('workflows')) {
    for (const key of Object.keys(manifest)) if (key.startsWith('src/routes/workflows')) visit(key);
  }
  return { bootstrap, scripts };
}

// Snapshot a single production build. Request paths never reach the filesystem.
function settingsFiles(
  dist: string,
  local: boolean,
  compose: boolean,
  proxy: boolean,
  scheduler: boolean,
  features: ReadonlySet<DashboardFeature>,
) {
  const { bootstrap, scripts } = consoleScripts(dist, features);
  const files = new Map<string, { type: string; data: Buffer; protected: boolean }>();
  const html = readFileSync(join(dist, 'index.html'), 'utf8');
  if (
    !html.includes('<head>') ||
    [localMarker, relayMarker, workerMarker, signInMarker, proxyMarker, schedulerMarker].some((marker) =>
      html.includes(marker),
    )
  ) {
    throw new Error('Expected an unconfigured Console build');
  }
  const page = html.replace(
    '<head>',
    '<head>' +
      (local ? localMarker : relayMarker + (proxy ? proxyMarker : signInMarker)) +
      (compose ? signInMarker : '') +
      (proxy && features.has('workflows')
        ? '<meta name="trogonai-modules" content="' + [...features].join(',') + '">'
        : '') +
      (scheduler ? schedulerMarker : ''),
  );
  const entry = { type: 'text/html; charset=utf-8', data: Buffer.from(page), protected: false };
  files.set('/provider-settings', entry);
  files.set('/provider-settings/', entry);
  const assets = join(dist, 'assets');
  for (const file of readdirSync(assets, { withFileTypes: true })) {
    const type = assetTypes.get(extname(file.name));
    if (!type || !file.isFile()) continue;
    const protectedScript = type === 'text/javascript' && !bootstrap.has('assets/' + file.name);
    if (protectedScript && !scripts.has('assets/' + file.name)) continue;
    files.set('/assets/' + file.name, {
      type,
      data: readFileSync(join(assets, file.name)),
      protected: protectedScript,
    });
  }
  return files;
}

const forwarded = [
  'accept',
  'origin',
  'content-type',
  'content-length',
  'connect-protocol-version',
  'connect-timeout-ms',
];

function proxyAuthorization(req: ConsoleRequest) {
  const values = headerValues(req, 'authorization');
  if (values?.length === 1 && /^Bearer [A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+$/i.test(values[0])) {
    return values[0];
  }
}

// Private chunks need the same verified session as the page, even on a direct asset request.
async function proxyAssetStatus(req: ConsoleRequest, port: number) {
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

// Only the relay can tell which session a verified bearer belongs to, so it compares the tag a Board page sent with
// the exact bearer the Board call would spend.
async function proxySession(req: ConsoleRequest, port: number, tag: string): Promise<SessionCheck> {
  const authorization = proxyAuthorization(req);
  if (!authorization) return 'signed-out';
  const reply = await fetch('http://127.0.0.1:' + port + '/auth/session', {
    headers: { authorization, 'trogonai-session': tag },
    signal: AbortSignal.timeout(10_000),
    redirect: 'manual',
  });
  await reply.body?.cancel();
  if (reply.status === 401 || reply.status === 403) return 'signed-out';
  if (reply.status === 409 && reply.headers.get('trogonai-session') === 'mismatch') return 'changed';
  if (reply.status === 200 && reply.headers.get('content-type')?.split(';', 1)[0] === 'application/json')
    return 'current';
  throw new Error('The relay did not check the session.');
}

async function relayCredential(req: ConsoleRequest, relayPort: number, origin: string) {
  const cookie = requestCookie(req);
  if (!cookie) return undefined;
  const reply = await fetch('http://127.0.0.1:' + relayPort + '/internal/board-credential', {
    method: 'POST',
    headers: { Origin: origin, Cookie: cookie },
    signal: AbortSignal.timeout(5_000),
    redirect: 'manual',
  });
  if (reply.status !== 200) {
    await reply.body?.cancel();
    if (reply.status === 401 || reply.status === 403) return undefined;
    throw new Error('The relay did not release a credential.');
  }
  const body = await reply.text();
  if (body.length > 16 * 1024) throw new Error('The relay credential is too large.');
  const { token } = JSON.parse(body) as { token?: unknown };
  if (typeof token === 'string' && /^[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+$/.test(token)) return token;
  throw new Error('The relay returned an unusable credential.');
}

// A caller's own bearer travels to the relay the same way whether the trusted proxy or an API client attached it.
type ForwardedCredentials = 'cookie' | 'bearer' | 'none';

function forward(
  req: ConsoleRequest,
  res: ConsoleResponse,
  port: number,
  credentials: ForwardedCredentials,
  mode?: ConsoleAuthMode,
) {
  const headers: Record<string, string> = {};
  for (const name of forwarded) {
    const values = headerValues(req, name);
    if (!values) continue;
    if (values.length !== 1) return res.writeHead(400).end();
    headers[name] = values[0];
  }

  const path = req.url?.split('?', 1)[0];
  if (credentials === 'bearer') {
    // Only the Rust relay verifies the signature and authorizes the subject.
    const authorization = proxyAuthorization(req);
    if (!authorization) return res.writeHead(401).end();
    headers.authorization = authorization;
    const tags = headerValues(req, 'trogonai-session');
    if (req.method === 'POST' && tags) {
      if (tags.length !== 1 || !/^[A-Za-z0-9_-]+$/.test(tags[0])) {
        return res.writeHead(409, { 'TrogonAI-Session': 'mismatch' }).end();
      }
      headers['trogonai-session'] = tags[0];
    }
  } else if (credentials !== 'none') {
    const cookies = headerValues(req, 'cookie');
    if (cookies && cookies.length !== 1) return res.writeHead(400).end();
    const session = requestCookie(req);
    if (session) headers.cookie = session;
    else if (/(^|;)\s*__Host-trogon_console\s*(=|;|$)/.test(req.headers.cookie ?? '')) return res.writeHead(400).end();
  }
  if (path === '/auth/provider/callback') {
    const bindings = (req.headers.cookie ?? '')
      .split(';')
      .map((pair) => pair.trim())
      .filter((pair) => pair.startsWith('__Host-trogon_connector_oauth='));
    if (bindings.length > 1) return res.writeHead(400).end();
    if (bindings.length) headers.cookie = [headers.cookie, bindings[0]].filter(Boolean).join('; ');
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
    if (mode === 'direct-oidc' && path === '/auth/callback' && [400, 401, 403].includes(reply.statusCode ?? 0)) {
      reply.resume();
      return res.writeHead(303, { Location: '/provider-settings?signin=denied' }).end();
    }
    for (const name of ['content-type', 'location', 'set-cookie']) {
      if (name === 'set-cookie' && credentials === 'none') continue;
      // The relay has revoked the session, so its cookie is already dead. This reply can arrive after another tab
      // signs in, and clearing the cookie then would drop that newer session.
      if (name === 'set-cookie' && req.url === '/auth/logout') continue;
      const value = reply.headers[name];
      if (value !== undefined) res.setHeader(name, value);
    }
    if (credentials === 'bearer' && reply.statusCode === 409 && reply.headers['trogonai-session'] === 'mismatch') {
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
      natsAdministrationPort?: number;
      authMode?: ConsoleAuthMode;
      // Accept the bearer of an API client beside browser sign-in. The relay must accept API tokens too.
      apiTokens?: boolean;
      proxyCAFile?: string;
      boardUpstream?: URL;
      boardNats?: BoardNats;
      workflowUpstream?: string;
      boardTerminalUpstream?: URL;
      sandboxApiKey?: string;
    }
  | {
      localOAuth: Pick<ReturnType<typeof localOAuth>, 'handle' | 'session'>;
      gateway?: string;
      composeIssuer?: unknown;
      probe?: ReturnType<typeof gatewayProbe>;
      board?: ReturnType<typeof boardGateway>;
      boardConfigured?: boolean;
      scheduler?: HostedScheduler;
    };

export type UpgradeHandler = (req: IncomingMessage, socket: Duplex, head: Buffer) => void;
type ConsoleHandler = (req: ConsoleRequest, res: ConsoleResponse) => void;

export function providerConsole(
  options: { dist: string; origin: string; features?: ReadonlySet<DashboardFeature> } & Backend,
): ReturnType<typeof withConsoleHealth> & { upgrade: UpgradeHandler; proxyCAFile?: string; close: () => void } {
  const { origin, dist } = options;
  const local = 'localOAuth' in options;
  if (local === 'relayPort' in options) throw new Error('Expected exactly one Console backend');
  const mode = local ? 'oidc' : (options.authMode ?? 'oidc');
  const proxyCAFile = local ? undefined : options.proxyCAFile;
  const url = consoleOrigin(origin, mode, proxyCAFile);
  const proxy = !local && mode === 'trusted-proxy';
  const hosted = mode === 'direct-oidc';
  const apiTokens = !local && options.apiTokens === true;
  if (apiTokens && !hosted) throw new Error('API tokens require the direct-oidc authentication mode');
  // With API tokens on, an Authorization header decides who the request acts for, even an unusable one. The cookie
  // beside it is never read, so one request cannot act as two people.
  const tokenRequest = (req: ConsoleRequest) => apiTokens && headerValues(req, 'authorization') !== undefined;
  if ('relayPort' in options) {
    const { relayPort } = options;
    if (!Number.isInteger(relayPort) || relayPort < 1 || relayPort > 65535 || relayPort === Number(url.port || 443)) {
      throw new Error('Expected a separate loopback relay port');
    }
  }
  const compose = local && !!options.gateway;
  const allowedPeer = (req: ConsoleRequest) => {
    if (proxyCAFile) return req.socket instanceof TLSSocket && req.socket.authorized;
    return (
      hosted || req.socket.remoteAddress === '127.0.0.1' || (compose && req.socket.remoteAddress === options.gateway)
    );
  };
  const boardConfigured = local
    ? compose && ('boardConfigured' in options ? options.boardConfigured === true : options.board !== undefined)
    : options.boardUpstream !== undefined || options.boardTerminalUpstream !== undefined;
  const workflow = local ? undefined : workflowPort(options.workflowUpstream);
  const features = consoleFeatures(
    options.features ?? new Set<DashboardFeature>(),
    compose ? 'compose' : local ? 'local' : 'relay',
    boardConfigured,
    workflow !== undefined,
  );
  const publishedFeatures = boardConfigured
    ? features
    : new Set([...features].filter((feature) => feature !== 'board'));
  const capabilities = JSON.stringify({ kind: 'DashboardFeatures', spec: { enabled: [...publishedFeatures] } });
  const discovery = compose ? composeAuthentication(origin, options.composeIssuer) : undefined;
  const boardPages = features.has('board');
  const entry =
    features.has('workflows') && !publishedFeatures.has('board') ? '/workflows' : boardPages ? '/boards' : undefined;
  const session = local
    ? options.localOAuth.session
    : (req: ConsoleRequest) =>
        checkSession(req, (cookie, signal) =>
          fetch('http://127.0.0.1:' + options.relayPort + '/auth/session', {
            method: 'POST',
            headers: { Origin: origin, Cookie: cookie },
            signal,
            redirect: 'manual',
          }),
        );
  const sameOrigin = consolePageRequest(origin, tokenRequest);
  if ('scheduler' in options && options.scheduler && !compose)
    throw new Error('Expected the Compose Console, the only one that admits a single operator, to host the scheduler');
  const scheduler =
    local && features.has('sample-dashboard') ? options.scheduler?.(operatorGuard(origin, session)) : undefined;
  const files = features.size ? settingsFiles(dist, local, compose, proxy, !!scheduler, features) : undefined;
  const board = local
    ? compose
      ? options.board
      : undefined
    : boardPages
      ? boardGateway({
          upstream: options.boardUpstream,
          nats: options.boardNats,
          terminalUpstream: options.boardTerminalUpstream,
          credentials: (proxy ? 'trusted-proxy' : 'oidc') satisfies BoardCredentials,
          sandboxApiKey: mode === 'oidc' ? options.sandboxApiKey : undefined,
          sessionToken: proxy
            ? undefined
            : async (req) =>
                tokenRequest(req)
                  ? proxyAuthorization(req)?.slice('Bearer '.length)
                  : relayCredential(req, options.relayPort, origin),
          sessionTag: proxy ? undefined : (req) => sessionTag(req as ConsoleRequest),
          verifySession: async (req, tag) => {
            if (proxy) return proxySession(req as ConsoleRequest, options.relayPort, tag);
            // A tag names a cookie session, which a token never belongs to.
            if (tokenRequest(req)) return 'changed';
            const current = sessionTag(req as ConsoleRequest);
            return current === undefined ? 'signed-out' : current === tag ? 'current' : 'changed';
          },
          sameOrigin,
        })
      : undefined;
  const listener: ConsoleHandler = async (req, res) => {
    res.setHeader('X-Content-Type-Options', 'nosniff');
    res.setHeader('Referrer-Policy', 'no-referrer');
    if (!allowedPeer(req) || !matchesHost(req, url.host)) {
      return res.writeHead(403).end();
    }
    const target = req.url ?? '';
    const path = target.split('?', 1)[0];
    if (tokenRequest(req) && cookieOnly(target)) return res.writeHead(401).end();
    if (!local && workflow && features.has('workflows') && workflowPaths.has(target)) {
      if (!sameOrigin(req as IncomingMessage)) return res.writeHead(403).end();
      return forwardWorkflow(req, res, workflow, async (tag) => {
        if (proxy) {
          const state = await proxySession(req, options.relayPort, tag);
          return state === 'current' ? proxyAuthorization(req) : state === 'changed' ? 'changed' : undefined;
        }
        if (!requestCookie(req)) return undefined;
        if (sessionTag(req) !== tag) return 'changed';
        const token = await relayCredential(req, options.relayPort, origin);
        return token ? 'Bearer ' + token : undefined;
      });
    }
    if (board && isBoardRequest(target)) {
      if (local) {
        const status = (await session(req as ConsoleRequest)).status;
        if (status !== 204) return res.writeHead(status).end();
      }
      // A Board path this Console does not serve, such as local token entry when deployed, is answered below.
      if (board.handle(req as IncomingMessage, res as ServerResponse)) return;
    }
    if (!files) return res.writeHead(404).end();
    if (scheduler && isSchedulerRequest(path)) {
      return scheduler.middleware(req, res, () => res.writeHead(404).end());
    }
    if (discovery !== undefined && req.method === 'GET' && gets.has(path)) {
      return res.writeHead(200, { 'Content-Type': 'application/json' }).end(discovery);
    }
    const read = req.method === 'GET' || req.method === 'HEAD';
    if (read && path === '/' && (compose || entry || (hosted && features.has('provider-settings')))) {
      return res
        .writeHead(303, { Location: compose ? '/provider-settings?view=personal' : (entry ?? '/provider-settings') })
        .end();
    }
    const feature = dashboardFeature(path) ?? (isBoardPath(path) ? 'board' : undefined);
    // The relay returns sign-in to Provider Settings even when that page is disabled.
    if (read && entry && feature === 'provider-settings' && !features.has(feature)) {
      return res.writeHead(303, { Location: entry }).end();
    }
    if (feature && !features.has(feature)) return res.writeHead(404).end();
    const dashboard =
      read && feature && feature !== 'provider-settings' && feature !== 'board' && feature !== 'workflows';
    const hostedPage = read && (feature === 'workflows' || (boardPages && isBoardPath(path)));
    const file = read ? files.get(dashboard || hostedPage ? '/provider-settings' : path) : undefined;
    const listener = features.has('gateway') && path === gatewayPath;
    const capabilitiesRequest = path === capabilitiesPath;
    if (listener || capabilitiesRequest) {
      if (req.method !== 'GET') return res.writeHead(405, { Allow: 'GET' }).end();
      if (target !== path) return res.writeHead(400).end();
      if (
        (req.headers.origin !== undefined && req.headers.origin !== origin) ||
        (req.headers['sec-fetch-site'] !== undefined && req.headers['sec-fetch-site'] !== 'same-origin')
      )
        return res.writeHead(403).end();
    }
    if (dashboard || file?.protected || listener || capabilitiesRequest) {
      const status = proxy
        ? await proxyAssetStatus(req, options.relayPort)
        : tokenRequest(req)
          ? 401
          : (await session(req)).status;
      if (dashboard && (status === 401 || status === 403)) {
        // A validated path fragment stays in this tab and never enters the OIDC flow.
        const returnPath = path === '/nats-administration' ? target : path;
        return res.writeHead(303, { Location: '/provider-settings?view=personal#' + returnPath }).end();
      }
      if (status !== 204) return res.writeHead(status).end();
      if (capabilitiesRequest) {
        return res.writeHead(200, { 'Content-Type': 'application/json' }).end(capabilities);
      }
      if (listener && local && options.probe) {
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
      (features.has('request-history') && historyPosts.has(target)) ||
      (features.has('worker-access') && workerPosts.has(target)) ||
      (((!local && !proxy) || compose) && target === '/auth/session');
    if (req.method === 'POST' && admitted) {
      const origins = headerValues(req, 'origin') ?? (tokenRequest(req) ? [origin] : []);
      if (origins.length !== 1 || origins[0] !== origin) return res.writeHead(403).end();
      if (path === '/auth/logout' && namesAnotherSession(req))
        return res.writeHead(409, { 'TrogonAI-Session': 'mismatch' }).end();
    } else if (
      req.method !== 'GET' ||
      (!callbacks.has(path) && !gets.has(path) && !(proxy && target === '/auth/session'))
    ) {
      return res.writeHead(404).end();
    }
    if (local) {
      if (compose && sessionRoutes.has(path)) return options.localOAuth.handle(req, res, features);
      if (
        (!path.startsWith('/auth/provider/') && !path.startsWith('/auth/chatgpt/')) ||
        path === '/auth/provider/reconnect' ||
        path === '/auth/provider/test'
      )
        return res.writeHead(404).end();
      return options.localOAuth.handle(req, res, features);
    }
    if (!proxy && target === '/auth/session') {
      if (req.headers['transfer-encoding'] || (req.headers['content-length'] ?? '0') !== '0')
        return res.writeHead(400).end();
      // HTTP/2 may carry DATA frames without a Content-Length field.
      if ('stream' in req) {
        for await (const chunk of req.iterator({ destroyOnReturn: false })) {
          if (chunk.length) return res.writeHead(400).end();
        }
      }
      return reportSession(req, res, await session(req));
    }
    if (req.method === 'POST' && target === natsAdministrationPath) {
      if (!features.has('nats-administration')) return res.writeHead(404).end();
      if (!('natsAdministrationPort' in options) || options.natsAdministrationPort === undefined)
        return res.writeHead(503).end();
      return forward(req, res, options.natsAdministrationPort, proxy ? 'bearer' : 'cookie');
    }
    const credentials = gets.has(path) ? 'none' : proxy || tokenRequest(req) ? 'bearer' : 'cookie';
    forward(req, res, options.relayPort, credentials, mode);
  };
  const upgrade: UpgradeHandler = (req, socket, head) => {
    const refuse = (status: string) => {
      socket.once('error', () => socket.destroy());
      socket.end(`HTTP/1.1 ${status}\r\nConnection: close\r\nContent-Length: 0\r\n\r\n`);
    };
    if (!allowedPeer(req) || !sameOrigin(req)) {
      return refuse('403 Forbidden');
    }
    if (!board || !boardTerminalTarget(req.url)) return refuse('404 Not Found');
    // A terminal opens for a person this server has verified, and only Board verifies an API token.
    if (tokenRequest(req)) return refuse('401 Unauthorized');
    if (!local) return void board.upgrade(req, socket, head);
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
  return Object.assign(withConsoleHealth(listener), { upgrade, proxyCAFile, close: () => scheduler?.close() });
}
