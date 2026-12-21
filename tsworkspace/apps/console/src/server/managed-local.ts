import { lstatSync } from 'node:fs';
import { request } from 'node:http';
import { dirname } from 'node:path';
import { Readable } from 'node:stream';

import { sessionCookie, sessionRoutes } from './console-sign-in.ts';
import type { TraceParent } from './telemetry/plan-traces.ts';

export type ManagedLocal = {
  readonly compose: boolean;
  request(
    path: string,
    body: string,
    cookie: string | undefined,
    signal?: AbortSignal,
    traceparent?: TraceParent,
  ): Promise<Response>;
};

const operations = new Set([
  '/ready',
  '/auth/chatgpt/ledger',
  '/auth/chatgpt/workers',
  '/auth/chatgpt/worker-access',
  '/auth/provider/ledger',
  '/auth/chatgpt/status',
  '/auth/chatgpt/connect',
  '/auth/chatgpt/models',
  '/auth/chatgpt/test',
  '/auth/chatgpt/disconnect',
  '/auth/chatgpt/cancel',
  '/auth/provider/status',
  '/auth/provider/connect',
  '/auth/provider/cancel',
  '/auth/provider/disconnect',
  '/auth/provider/callback',
  '/auth/provider/manual',
]);

// No provider credentials, caller-supplied destinations or generic HTTP proxy.
export function managedLocal(socketPath: string, origin: string, compose = false): ManagedLocal {
  const router = '__Host-trogonai-router-' + new URL(origin).port + '=';
  const plan = '__Host-trogonai-plan-' + new URL(origin).port + '=';
  return {
    compose,
    async request(path, body, cookie, signal, traceparent) {
      if (!operations.has(path) && !(compose && sessionRoutes.has(path))) throw new Error('Unknown local operation');
      const traceable = path === '/auth/chatgpt/models' || path === '/auth/chatgpt/test';
      const parent = lstatSync(dirname(socketPath));
      const socket = lstatSync(socketPath);
      if (
        !parent.isDirectory() ||
        parent.uid !== process.getuid?.() ||
        parent.mode & 0o077 ||
        !socket.isSocket() ||
        socket.uid !== parent.uid ||
        socket.mode & 0o077
      )
        throw new Error('Unsafe local backend socket');
      const session = compose ? sessionCookie(cookie) : undefined;
      const openRouter =
        path.startsWith('/auth/provider/') &&
        !(path === '/auth/provider/callback' && new URLSearchParams(body).has('receipt'));
      const selected = cookie?.split(/;\s*/).filter((item) => {
        if (!compose) return item.startsWith(plan) || item.startsWith(router);
        return (
          item === session || (openRouter && item.startsWith(router) && /^[\w-]{43}$/.test(item.slice(router.length)))
        );
      });
      return new Promise<Response>((resolve, reject) => {
        const upstream = request({
          socketPath,
          path,
          method: 'POST',
          agent: false,
          headers: {
            'Content-Type': 'application/x-www-form-urlencoded',
            'Content-Length': Buffer.byteLength(body),
            ...(traceable && traceparent && { traceparent }),
            ...(selected?.length && { Cookie: selected.join('; ') }),
          },
          signal: AbortSignal.any([AbortSignal.timeout(95_000), ...(signal ? [signal] : [])]),
        });
        upstream.once('error', reject);
        upstream.once('response', (reply) => {
          try {
            const headers = new Headers();
            for (const name of ['content-type', 'set-cookie', 'location']) {
              const values = reply.headersDistinct[name] ?? [];
              if (values.length > 1) throw new Error('Ambiguous backend reply');
              if (values.length) headers.set(name, values[0]);
            }
            const status = reply.statusCode ?? 502;
            if (path === '/auth/session' && reply.statusCode === 204) {
              const name = 'x-trogonai-session-seconds';
              const seconds = reply.headersDistinct[name];
              if (seconds?.length === 1) headers.set(name, seconds[0]);
            }
            if (path === '/auth/chatgpt/test') {
              const verified = reply.headersDistinct['x-trogonai-upstream'];
              if (verified?.length === 1 && verified[0] === '1') headers.set('x-trogonai-upstream', '1');
            }
            if (status === 401 && traceable) {
              const recovery = reply.headersDistinct['x-trogonai-recovery'];
              if (recovery?.length === 1) headers.set('x-trogonai-recovery', recovery[0]);
            }
            if (path === '/auth/chatgpt/test' && status === 502) {
              const observed = reply.headersDistinct['trogon-relay-rejected-status'];
              if (observed?.length === 1 && /^[2-5]\d\d$/.test(observed[0]))
                headers.set('trogon-relay-rejected-status', observed[0]);
            }
            const empty = [204, 205, 304].includes(status);
            if (empty) reply.resume();
            resolve(
              new Response(empty ? null : (Readable.toWeb(reply) as ReadableStream<Uint8Array>), { status, headers }),
            );
          } catch {
            reply.destroy();
            reject(new Error('Invalid backend reply'));
          }
        });
        upstream.end(body);
      });
    },
  };
}
