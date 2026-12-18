import type { IncomingMessage, ServerResponse } from 'node:http';

import type { SpanExporter } from '@opentelemetry/sdk-trace';

import { ledgerPage, ledgerRequest } from '../event-ledger.ts';
import type { PlanDeployment } from '../plan-deployment.ts';
import type { ManagedLocal } from './managed-local.ts';
import { planConsole } from './plan-console.ts';
import { readJson } from './plan-responses.ts';

const callback = '/auth/provider/callback';
async function readBody(req: IncomingMessage) {
  const chunks: Buffer[] = [];
  let size = 0;
  for await (const chunk of req) {
    size += chunk.length;
    if (size > 16_384) return;
    chunks.push(chunk);
  }
  return Buffer.concat(chunks).toString('utf8');
}

export function localOAuth(origin: string, backend: ManagedLocal, deployment: PlanDeployment, exporter?: SpanExporter) {
  const plans = planConsole(origin, backend, deployment, exporter);
  async function handle(req: IncomingMessage, res: ServerResponse) {
    let path = req.url ?? '';
    const type = req.headers['content-type']?.split(';')[0];
    let body = req.method === 'POST' ? await readBody(req) : '';
    if (body === undefined) return res.writeHead(413).end();
    if (path.split('?')[0] === callback) {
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
      if (path === '/auth/chatgpt/ledger' || path === '/auth/provider/ledger') {
        const params = new URLSearchParams(body);
        const fields = ledgerRequest.safeParse(Object.fromEntries(params));
        if (
          req.headersDistinct['content-type']?.length !== 1 ||
          type !== 'application/x-www-form-urlencoded' ||
          params.size !== new Set(params.keys()).size ||
          !fields.success ||
          fields.data.slot === (path === '/auth/chatgpt/ledger' ? 'default' : 'personal')
        )
          return res.writeHead(400).end();
        if (req.headersDistinct.cookie?.length !== 1) return res.writeHead(403).end();
        const reply = await backend.request(path, params.toString(), req.headers.cookie, AbortSignal.timeout(12_000));
        if (reply.status !== 200 || reply.headers.has('location') || reply.headers.has('set-cookie')) {
          await reply.body?.cancel();
          return res.writeHead([400, 403, 409].includes(reply.status) ? reply.status : 503).end();
        }
        const page = ledgerPage.parse(await readJson(reply, 32_768));
        return res.writeHead(200, { 'Content-Type': 'application/json' }).end(JSON.stringify(page));
      }
      if (path.startsWith('/auth/chatgpt/')) return plans.handle(req, res, body);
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
    if (
      cookie &&
      (!status || reply.status !== 200 || !cookie.startsWith('__Host-trogonai-router-' + new URL(origin).port + '='))
    )
      throw new Error('Unexpected browser binding');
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
    handle(req: IncomingMessage, res: ServerResponse) {
      void handle(req, res).catch(() => {
        if (!res.headersSent) res.writeHead(503).end();
        else res.destroy();
      });
    },
    close: () => plans.close(),
  };
}
