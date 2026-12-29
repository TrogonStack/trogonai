import { once } from 'node:events';
import { chmodSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { createServer, request, type ServerResponse } from 'node:http';
import type { AddressInfo } from 'node:net';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

import { onTestFinished } from 'vitest';

import type { DashboardFeature } from '../../lib/dashboard-features';
import type { HostedScheduler } from '../hosted-scheduler';
import { gatewayProbe } from '../llm-gateway';
import { localOAuth } from '../local-oauth';
import { managedLocal } from '../managed-local';
import { providerConsole } from '../provider-console';

export const origin = 'https://localhost:8443';
export const deployment = { organization: 'example', environment: 'test', displayName: 'Local Test' };
export const issuer = 'https://login.localhost:9444/realms/example';
export const session = '__Host-trogon_console=' + 's'.repeat(43);
export const personal = 'slot=personal';
export const browser = '__Host-trogonai-plan-8443=' + 'b'.repeat(43);
type Call = {
  path: string;
  body: string;
  cookie?: string;
  method?: string;
  auth?: string;
  traceparent?: string;
  tracestate?: string;
  baggage?: string;
};

export function json(res: ServerResponse, data: object, status = 200) {
  res.writeHead(status, { 'content-type': 'application/json' }).end(JSON.stringify(data));
}

// Exercise the real HTTP routes and private socket transport. Only the Rust peer is substituted.
export async function fixture(
  reply: (call: Call, res: ServerResponse) => void,
  configuredOrigin = origin,
  gateway?: string,
  listenerPort?: string,
  enabled: DashboardFeature[] = [
    'provider-settings',
    'gateway',
    'worker-access',
    'request-history',
    'setup',
    'sample-dashboard',
  ],
  backendOrScheduler: 'local' | 'relay' | HostedScheduler = 'local',
  schedulerOverride?: HostedScheduler,
) {
  const dist = mkdtempSync(join(tmpdir(), 'plan-'));
  const socket = join(dist, 'backend.sock');
  mkdirSync(join(dist, 'assets'));
  writeFileSync(join(dist, 'index.html'), '<head></head>');
  mkdirSync(join(dist, '.vite'));
  writeFileSync(
    join(dist, '.vite', 'manifest.json'),
    JSON.stringify({
      'index.html': { file: 'assets/login.js', imports: ['runtime'], dynamicImports: ['src/demo.tsx'] },
      runtime: { file: 'assets/runtime.js' },
      // The Board Console shares the router, so Vite puts it, and the route imports, in a chunk of its own.
      'src/demo.tsx': {
        file: 'assets/demo-test.js',
        imports: ['_router.js'],
        dynamicImports: ['src/routes/projects.tsx'],
      },
      '_router.js': {
        file: 'assets/router.js',
        dynamicImports: ['src/routes/projects.tsx', 'src/routes/boards.index.tsx'],
      },
      'src/routes/boards.index.tsx': { file: 'assets/board-route.js' },
      'src/routes/projects.tsx': { file: 'assets/route.js' },
      'src/features/gateway-dashboard/gateway-dashboard.tsx': { file: 'assets/gateway.js' },
      'src/features/gateway-dashboard/account-launcher.tsx': { file: 'assets/setup.js' },
      'src/features/provider-settings/worker-access.tsx': { file: 'assets/workers.js' },
      'src/features/provider-settings/event-ledger.tsx': { file: 'assets/ledger.js' },
      'src/features/provider-settings/request-traces.tsx': { file: 'assets/traces.js' },
      'src/features/provider-settings/provider-settings.tsx': { file: 'assets/settings.js' },
      'src/routes/nats-administration.index.tsx': { file: 'assets/nats-administration.js' },
      'src/board-console.tsx': { file: 'assets/board-console.js' },
    }),
  );
  for (const name of [
    'login',
    'runtime',
    'router',
    'route',
    'board-route',
    'settings',
    'demo-test',
    'unlisted',
    'gateway',
    'setup',
    'workers',
    'ledger',
    'traces',
    'board-console',
    'nats-administration',
  ])
    writeFileSync(join(dist, 'assets', name + '.js'), 'export {}');
  const calls: Call[] = [];
  const peer = createServer(async (req, res) => {
    let body = '';
    for await (const part of req) body += part;
    const call = {
      path: req.url ?? '',
      body,
      method: req.method,
      cookie: req.headers.cookie,
      auth: req.headers.authorization,
      traceparent: req.headersDistinct.traceparent?.join(','),
      tracestate: req.headersDistinct.tracestate?.join(','),
      baggage: req.headersDistinct.baggage?.join(','),
    };
    calls.push(call);
    reply(call, res);
  });
  const backend = typeof backendOrScheduler === 'string' ? backendOrScheduler : 'local';
  const scheduler = typeof backendOrScheduler === 'string' ? schedulerOverride : backendOrScheduler;
  if (backend === 'relay') peer.listen(0, '127.0.0.1');
  else peer.listen(socket);
  await once(peer, 'listening');
  if (backend === 'local') chmodSync(socket, 0o600);
  const start = () =>
    localOAuth(
      configuredOrigin,
      managedLocal(socket, configuredOrigin, !!gateway),
      deployment,
      undefined,
      gateway ? issuer : undefined,
    );
  let consoleServer = backend === 'local' ? start() : undefined;
  const relayPort = backend === 'relay' ? (peer.address() as AddressInfo).port : undefined;
  const handler =
    backend === 'relay'
      ? providerConsole({
          features: new Set(enabled),
          dist,
          origin: configuredOrigin,
          relayPort: relayPort!,
          authMode: 'oidc',
          scheduler,
        })
      : providerConsole({
          features: new Set(enabled),
          dist,
          origin: configuredOrigin,
          gateway,
          probe: listenerPort ? gatewayProbe(listenerPort) : undefined,
          scheduler,
          localOAuth: {
            handle: (req, res, features) => consoleServer!.handle(req, res, features),
            session: (req) => consoleServer!.session(req),
          },
        });
  const client = createServer(handler).listen(0, '127.0.0.1');
  onTestFinished(() => {
    consoleServer?.close();
    for (const server of [client, peer]) {
      server.closeAllConnections();
      server.close();
    }
    rmSync(dist, { recursive: true, force: true });
  });
  await once(client, 'listening');
  const address = client.address();
  if (!address || typeof address === 'string') throw new Error('Missing Console port');
  const { port } = address;
  async function send(
    path: string,
    options: {
      method?: string;
      body?: string;
      cookie?: string;
      origin?: string;
      site?: string;
      type?: string;
      accept?: string;
      onBody?: (text: string) => void;
      signal?: AbortSignal;
      headers?: Record<string, string | string[] | undefined>;
      propagation?: { traceparent: string; tracestate: string; baggage: string };
    } = {},
  ) {
    const {
      method = 'POST',
      body = '',
      cookie,
      origin: source = configuredOrigin,
      type = 'application/x-www-form-urlencoded',
    } = options;
    const req = request({
      host: '127.0.0.1',
      port,
      path,
      method,
      signal: options.signal,
      headers: {
        host: new URL(configuredOrigin).host,
        origin: source,
        'content-type': type,
        ...(options.site && { 'Sec-Fetch-Site': options.site }),
        ...(options.accept && { accept: options.accept }),
        ...(cookie && { cookie }),
        ...options.headers,
        ...options.propagation,
      },
    });
    req.end(body);
    const [response] = await once(req, 'response');
    let text = '';
    for await (const chunk of response.setEncoding('utf8')) {
      text += chunk;
      options.onBody?.(text);
    }
    return {
      status: response.statusCode,
      headers: response.headers,
      text,
      data: response.headers['content-type']?.includes('application/json') ? JSON.parse(text) : undefined,
    };
  }
  return {
    send,
    handler,
    dist,
    async nextClose() {
      const [, res] = await once(client, 'request');
      await once(res, 'close');
    },
    call(action: string, body = personal, key = gateway ? session : browser, source = configuredOrigin) {
      return send('/auth/chatgpt/' + action, { body, cookie: key, origin: source });
    },
    calls,
    socket,
    restart() {
      if (!consoleServer) return;
      consoleServer.close();
      consoleServer = start();
    },
  };
}
