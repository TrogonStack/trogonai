import { request, type IncomingMessage } from 'node:http';
import { TLSSocket } from 'node:tls';

export const gatewayPath = '/__console/llm-gateway';

export function isLocalRequest({ socket, headers }: IncomingMessage): boolean {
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

// Only providerConsole exposes this probe, after checking the Console session.
// The browser cannot choose its target, supply headers or trigger a redirect.
export function gatewayProbe(configuredPort = '8319', host: '127.0.0.1' | 'host.docker.internal' = '127.0.0.1') {
  const port = Number(configuredPort);
  if (!/^[1-9]\d{0,4}$/.test(configuredPort) || port > 65535) {
    throw new Error('TROGONAI_LLM_GATEWAY_PORT must be an integer between 1 and 65535');
  }

  return () =>
    new Promise<{ port: number; status: 'reachable' | 'unexpected' | 'unreachable' }>((resolve) => {
      const check = request({
        host,
        port,
        method: 'HEAD',
        path: '/api/hello',
        agent: false,
        signal: AbortSignal.timeout(1500),
      });
      check.once('response', (response) => {
        response.resume();
        resolve({ port, status: response.statusCode === 204 ? 'reachable' : 'unexpected' });
      });
      check.once('error', () => resolve({ port, status: 'unreachable' }));
      check.end();
    });
}
