import type { SpanExporter } from '@opentelemetry/sdk-trace';

import { ledgerPage, ledgerRequest } from '../event-ledger.ts';
import type { DashboardFeature } from '../lib/dashboard-features.ts';
import type { PlanDeployment } from '../plan-deployment.ts';
import { workerChange, workerPage, workerRequest } from '../worker-access.ts';
import { headerValues, type ConsoleRequest, type ConsoleResponse } from './console-http.ts';
import { consoleIssuer, consoleSignIn, localSession, sessionCookie, sessionRoutes } from './console-sign-in.ts';
import type { ManagedLocal } from './managed-local.ts';
import { planConsole, planCookie } from './plan-console.ts';
import { readJson } from './plan-responses.ts';

const callback = '/auth/provider/callback';
// A malformed audit summary must not strand valid grants that an owner may need to revoke.
const workerSummary = workerPage.extend({ activity: workerPage.shape.activity.catch(null) });
const accountOperations = {
  '/auth/chatgpt/ledger': { request: ledgerRequest, page: ledgerPage },
  '/auth/provider/ledger': { request: ledgerRequest, page: ledgerPage },
  '/auth/chatgpt/workers': { request: workerRequest, page: workerSummary },
  '/auth/chatgpt/worker-access': { request: workerChange, page: null },
};

async function readBody(req: ConsoleRequest) {
  const chunks: Buffer[] = [];
  let size = 0;
  for await (const chunk of req) {
    size += chunk.length;
    if (size > 16_384) return;
    chunks.push(chunk);
  }
  return Buffer.concat(chunks).toString('utf8');
}

export function localOAuth(
  origin: string,
  backend: ManagedLocal,
  deployment: PlanDeployment,
  exporter?: SpanExporter,
  configuredIssuer?: unknown,
) {
  const issuer = backend.compose ? consoleIssuer(configuredIssuer) : undefined;
  const plans = planConsole(origin, backend, deployment, exporter);
  async function handle(req: ConsoleRequest, res: ConsoleResponse, features: ReadonlySet<DashboardFeature>) {
    let path = req.url ?? '';
    const type = req.headers['content-type']?.split(';')[0];
    let body = req.method === 'POST' ? await readBody(req) : '';
    if (body === undefined) return res.writeHead(413).end();
    const route = path.split('?')[0];
    if (issuer) {
      if ((headerValues(req, 'cookie')?.length ?? 0) > 1) return res.writeHead(401).end();
      if (sessionRoutes.has(route)) {
        if (route === '/auth/login' || route === '/auth/logout') plans.forget(req.headers.cookie);
        return consoleSignIn(req, res, route, body, origin, issuer, backend);
      }
      if (!sessionCookie(req.headers.cookie)) return res.writeHead(401).end();
    }
    if (route === callback) {
      const manual = req.method === 'POST';
      if (manual && type !== 'text/plain') return res.writeHead(400).end();
      const target = manual ? body : origin + path;
      const prefix = origin + callback + '?';
      if (!target.startsWith(prefix) || target.includes('#')) return res.writeHead(400).end();
      body = target.slice(prefix.length);
      path = manual ? '/auth/provider/manual' : callback;
    } else {
      if (req.method !== 'POST' || (body && type !== 'application/x-www-form-urlencoded'))
        return res.writeHead(400).end();
      if (Object.hasOwn(accountOperations, path)) {
        const operation = accountOperations[path as keyof typeof accountOperations];
        const params = new URLSearchParams(body);
        const fields = operation.request.safeParse(Object.fromEntries(params));
        if (
          headerValues(req, 'content-type')?.length !== 1 ||
          type !== 'application/x-www-form-urlencoded' ||
          params.size !== new Set(params.keys()).size ||
          !fields.success ||
          fields.data.slot === (path === '/auth/provider/ledger' ? 'personal' : 'default')
        )
          return res.writeHead(400).end();
        const cookie =
          path === '/auth/provider/ledger'
            ? req.headers.cookie
            : planCookie(origin, req.headers.cookie, backend.compose);
        if (headerValues(req, 'cookie')?.length !== 1 || !cookie) return res.writeHead(403).end();
        const reply = await backend.request(path, params.toString(), cookie, AbortSignal.timeout(12_000));
        if (
          reply.status !== (operation.page ? 200 : 204) ||
          reply.headers.has('location') ||
          reply.headers.has('set-cookie')
        ) {
          await reply.body?.cancel();
          const known = [400, 401, 403, 409].includes(reply.status) || (!operation.page && reply.status === 412);
          return res.writeHead(known ? reply.status : 503).end();
        }
        if (!operation.page) return res.writeHead(204).end();
        const page = operation.page.parse(await readJson(reply, 32_768));
        if ('activity' in page && !features.has('request-history')) page.activity = null;
        return res.writeHead(200, { 'Content-Type': 'application/json' }).end(JSON.stringify(page));
      }
      if (path.startsWith('/auth/chatgpt/')) return plans.handle(req, res, body, features.has('request-history'));
      if (!path.startsWith('/auth/provider/')) return res.writeHead(404).end();
    }
    const reply = await backend.request(path, body, req.headers.cookie);
    const location = reply.headers.get('location');
    const cookie = reply.headers.get('set-cookie');
    const status = path === '/auth/provider/status';
    const connect = path === '/auth/provider/connect';
    if (
      location &&
      !(connect
        ? reply.status === 303 && /^https:\/\/openrouter\.ai\/auth\?[^#\s]+$/.test(location)
        : (path === callback || path === '/auth/provider/manual') &&
          (reply.status === 303 || reply.status === 204) &&
          /^\/provider-settings\?(?:oauth=returned(?:&slot=work)?|chatgpt=returned&slot=(?:personal|work))$/.test(
            location,
          ))
    )
      throw new Error('Invalid authorization redirect');
    if (reply.status === 303 && !location) throw new Error('Missing authorization redirect');
    if (cookie) {
      const prefix = '__Host-trogonai-router-' + new URL(origin).port + '=';
      if (
        !status ||
        reply.status !== 200 ||
        !cookie.startsWith(prefix) ||
        (backend.compose &&
          !/^[\w-]{43}; Path=\/; Secure; HttpOnly; SameSite=Lax; Max-Age=28800$/.test(cookie.slice(prefix.length)))
      )
        throw new Error('Unexpected browser binding');
    }
    if (status && reply.status === 200) {
      const data = await readJson(reply, 16_384);
      if (cookie) res.setHeader('Set-Cookie', cookie);
      return res.writeHead(200, { 'Content-Type': 'application/json' }).end(JSON.stringify(data));
    }
    await reply.body?.cancel();
    if (location) res.setHeader('Location', location);
    res.writeHead(reply.status).end();
  }
  return {
    handle(req: ConsoleRequest, res: ConsoleResponse, features: ReadonlySet<DashboardFeature>) {
      void handle(req, res, features).catch(() => {
        if (!res.headersSent) res.writeHead(503).end();
        else res.destroy();
      });
    },
    session: (req: ConsoleRequest) => localSession(req, backend),
    close: () => plans.close(),
  };
}
