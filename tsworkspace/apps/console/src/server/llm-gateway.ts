import { request } from 'node:http';

export const gatewayPath = '/__console/llm-gateway';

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
