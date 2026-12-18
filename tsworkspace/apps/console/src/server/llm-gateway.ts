import { request, type IncomingMessage, type ServerResponse } from 'node:http';
import { TLSSocket } from 'node:tls';

const path = '/__console/llm-gateway';

function isLocalRequest({ socket, headers }: IncomingMessage) {
  const { remoteAddress, localPort } = socket;
  if (remoteAddress !== '127.0.0.1' && remoteAddress !== '::1' && remoteAddress !== '::ffff:127.0.0.1') return false;

  const scheme = socket instanceof TLSSocket ? 'https' : 'http';
  const host = headers.host;
  const site = headers['sec-fetch-site'];
  return (
    (host === `127.0.0.1:${localPort}` || host === `localhost:${localPort}` || host === `[::1]:${localPort}`) &&
    (headers.origin === undefined || headers.origin === `${scheme}://${host}`) &&
    (site === undefined || site === 'same-origin')
  );
}

function probe(port: number) {
  return new Promise<'reachable' | 'unexpected' | 'unreachable'>((resolve) => {
    const check = request({
      host: '127.0.0.1',
      port,
      method: 'HEAD',
      path: '/api/hello',
      agent: false,
      signal: AbortSignal.timeout(1500),
    });
    check.once('response', (response) => {
      response.resume();
      resolve(response.statusCode === 204 ? 'reachable' : 'unexpected');
    });
    check.once('error', () => resolve('unreachable'));
    check.end();
  });
}

export function gatewayStatus(configuredPort = '8319') {
  const port = Number(configuredPort);
  if (!/^[1-9]\d{0,4}$/.test(configuredPort) || port > 65535) {
    throw new Error('TROGONAI_LLM_GATEWAY_PORT must be an integer between 1 and 65535');
  }

  return async (req: IncomingMessage, res: ServerResponse, next: () => void) => {
    if (req.url?.split('?')[0] !== path) return next();

    res.setHeader('Cache-Control', 'no-store');
    if (!isLocalRequest(req)) {
      res.writeHead(403).end();
      return;
    }
    if (req.method !== 'GET') {
      res.writeHead(405, { Allow: 'GET' }).end();
      return;
    }
    if (req.url !== path) {
      res.writeHead(400).end();
      return;
    }

    const status = await probe(port);
    res.writeHead(200, { 'Content-Type': 'application/json' }).end(JSON.stringify({ port, status }));
  };
}
