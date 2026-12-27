import { X509Certificate } from 'node:crypto';
import { readFileSync } from 'node:fs';
import type { IncomingMessage, OutgoingHttpHeaders } from 'node:http';
import {
  createSecureServer,
  type Http2ServerRequest,
  type SecureServerOptions,
  type ServerHttp2Session,
} from 'node:http2';
import type { Writable } from 'node:stream';

export type ConsoleRequest = IncomingMessage | Http2ServerRequest;
export interface ConsoleResponse extends Writable {
  readonly headersSent: boolean;
  statusCode: number;
  setHeader(name: string, value: string | string[]): void;
  writeHead(status: number, headers?: OutgoingHttpHeaders): this;
}

type Handler = (req: ConsoleRequest, res: ConsoleResponse) => void;

export function headerValues(req: ConsoleRequest, name: string) {
  if ('headersDistinct' in req) return req.headersDistinct[name];
  // HTTP/2 permits splitting Cookie across fields. Node rejoins them with "; ".
  if (name === 'cookie') return req.headers.cookie === undefined ? undefined : [req.headers.cookie];
  const values: string[] = [];
  for (let i = 0; i < req.rawHeaders.length; i += 2) {
    if (req.rawHeaders[i] === name) values.push(req.rawHeaders[i + 1]);
  }
  return values.length ? values : undefined;
}

export function matchesHost(req: ConsoleRequest, expected: string) {
  if ('authority' in req) {
    if (req.authority !== expected || req.scheme !== 'https') return false;
    if (req.headers.host === undefined) return true;
  }
  return headerValues(req, 'host')?.length === 1 && req.headers.host === expected;
}

export function withConsoleHealth(app: Handler) {
  let onDrained: (() => void) | undefined;
  let active = 0;
  const handler: Handler = async (req, res) => {
    res.setHeader('Cache-Control', 'no-store');
    const path = req.url?.split('?', 1)[0];
    if (path === '/-/liveness' || path === '/-/readiness') {
      if (req.method !== 'GET' && req.method !== 'HEAD') return res.writeHead(405, { Allow: 'GET, HEAD' }).end();
      return res.writeHead(onDrained && path === '/-/readiness' ? 503 : 200).end();
    }
    if (path?.startsWith('/-/') || path?.startsWith('/grpc.health.v1.Health/')) return res.writeHead(404).end();
    if (onDrained) return res.writeHead(503).end();
    active++;
    res.once('close', () => {
      if (--active === 0) onDrained?.();
    });
    try {
      await app(req, res);
    } catch {
      if (!res.headersSent) res.writeHead(503).end();
      else res.destroy();
    }
  };

  return Object.assign(handler, {
    drain(close: () => void) {
      if (onDrained) return;
      onDrained = close;
      if (active === 0) close();
    },
  });
}

export function createConsoleServer(
  tls: SecureServerOptions,
  handler: ReturnType<typeof withConsoleHealth> & { proxyCAFile?: string },
) {
  if (handler.proxyCAFile) {
    const ca = new X509Certificate(readFileSync(handler.proxyCAFile));
    if (!ca.ca) throw new Error('Expected a dedicated proxy client CA certificate.');
    // Probes have no client certificate. The HTTP and upgrade handlers require an authorized peer on every app route.
    tls = { ...tls, ca: ca.toString(), requestCert: true, rejectUnauthorized: false };
  }
  const server = createSecureServer({ ...tls, allowHTTP1: true }, handler);
  const sessions = new Set<ServerHttp2Session>();
  server.on('session', (session) => {
    sessions.add(session);
    session.once('close', () => sessions.delete(session));
  });

  const stop = () =>
    handler.drain(() => {
      server.close();
      for (const session of sessions) session.close();
    });
  process.once('SIGINT', stop);
  process.once('SIGTERM', stop);
  server.once('close', () => {
    process.off('SIGINT', stop);
    process.off('SIGTERM', stop);
  });
  return { server, stop };
}
