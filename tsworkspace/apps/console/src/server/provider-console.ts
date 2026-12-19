import { readFileSync, readdirSync } from 'node:fs';
import { request, type IncomingMessage, type RequestListener, type ServerResponse } from 'node:http';
import { extname, join } from 'node:path';

const callbacks = new Set(['/auth/callback', '/auth/provider/callback']);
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

export function matchesProviderPage(page: string, mode: 'relay' | 'local') {
  const relay = page.includes(relayMarker);
  const local = page.includes(localMarker);
  return mode === 'relay' ? relay && !local : mode === 'local' && local && !relay;
}

// Snapshot a single production build. Request paths never reach the filesystem.
function settingsFiles(dist: string, local: boolean) {
  const files = new Map<string, { type: string; data: Buffer }>();
  const html = readFileSync(join(dist, 'index.html'), 'utf8');
  if (!html.includes('<head>') || html.includes(localMarker) || html.includes(relayMarker)) {
    throw new Error('Expected an unconfigured Console build');
  }
  const page = html.replace('<head>', '<head>' + (local ? localMarker : relayMarker));
  const entry = { type: 'text/html; charset=utf-8', data: Buffer.from(page) };
  files.set('/provider-settings', entry);
  files.set('/provider-settings/', entry);
  const assets = join(dist, 'assets');
  for (const file of readdirSync(assets, { withFileTypes: true })) {
    const type = assetTypes.get(extname(file.name));
    if (!type || !file.isFile() || file.name.startsWith('demo-')) continue;
    files.set('/assets/' + file.name, { type, data: readFileSync(join(assets, file.name)) });
  }
  return files;
}

const forwarded = [
  'accept',
  'origin',
  'cookie',
  'content-type',
  'content-length',
  'connect-protocol-version',
  'connect-timeout-ms',
];

function forward(req: IncomingMessage, res: ServerResponse, port: number, includeCookie = true) {
  const headers: Record<string, string> = {};
  for (const name of forwarded) {
    if (name === 'cookie' && !includeCookie) continue;
    const values = req.headersDistinct[name];
    if (!values) continue;
    if (values.length !== 1) return res.writeHead(400).end();
    headers[name] = values[0];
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
      const value = reply.headers[name];
      if (value !== undefined) res.setHeader(name, value);
    }
    res.writeHead(reply.statusCode ?? 502);
    reply.pipe(res);
  });
  req.pipe(upstream);
}

type Backend = { relayPort: number } | { localOAuth: RequestListener; gateway?: string };

export function providerConsole(options: { dist: string; origin: string } & Backend): RequestListener {
  const { origin, dist } = options;
  const url = new URL(origin);
  if (url.protocol !== 'https:' || url.origin !== origin || !['localhost', '127.0.0.1'].includes(url.hostname)) {
    throw new Error('Expected a canonical HTTPS loopback origin');
  }
  if ('relayPort' in options) {
    const { relayPort } = options;
    if (!Number.isInteger(relayPort) || relayPort < 1 || relayPort > 65535 || relayPort === Number(url.port || 443)) {
      throw new Error('Expected a separate loopback relay port');
    }
  }
  const local = 'localOAuth' in options;
  if (local === 'relayPort' in options) throw new Error('Expected exactly one Console backend');
  const files = settingsFiles(dist, local);
  return (req, res) => {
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
    const file = files.get(path);
    if (file && (req.method === 'GET' || req.method === 'HEAD')) {
      // A no-referrer document would send Origin: null on form submissions.
      res.setHeader('Referrer-Policy', 'same-origin');
      res.setHeader('Content-Security-Policy', "frame-ancestors 'none'; base-uri 'none'; object-src 'none'");
      return res.writeHead(200, { 'Content-Type': file.type }).end(file.data);
    }
    if (req.method === 'POST' && (posts.has(target) || (local && localPosts.has(target)))) {
      if (req.headersDistinct.origin?.length !== 1 || req.headers.origin !== origin) return res.writeHead(403).end();
    } else if (req.method !== 'GET' || (!callbacks.has(path) && !gets.has(path))) {
      return res.writeHead(404).end();
    }
    if (local) {
      if (
        (!path.startsWith('/auth/provider/') && !path.startsWith('/auth/chatgpt/')) ||
        path === '/auth/provider/reconnect' ||
        path === '/auth/provider/test'
      )
        return res.writeHead(404).end();
      return options.localOAuth(req, res);
    }
    forward(req, res, options.relayPort, !gets.has(path));
  };
}
