import { request } from 'node:http';

export class RelayStartupError extends Error {}

export function relayPort(value: string | undefined, origin: string) {
  const port = Number(value);
  if (!value || !/^[1-9]\d{0,4}$/.test(value) || port > 65535 || port === Number(new URL(origin).port || 443)) {
    throw new RelayStartupError(
      'Set TROGONAI_PROVIDER_RELAY_PORT to the loopback port used by serve-provider-console, separate from the Console HTTPS port.',
    );
  }
  return port;
}

export async function checkProviderRelay(port: number, origin: string): Promise<void> {
  const ready = await new Promise<boolean>((resolve) => {
    const check = request({
      host: '127.0.0.1',
      port,
      method: 'POST',
      path: '/internal/provider-ready',
      headers: { Origin: origin, Accept: 'application/json' },
      agent: false,
      signal: AbortSignal.timeout(2500),
    });
    check.once('error', () => resolve(false));
    check.once('response', (response) => {
      response.destroy();
      resolve(
        response.statusCode === 204 &&
          response.headers['cache-control'] === 'no-store' &&
          response.headers['referrer-policy'] === 'no-referrer',
      );
    });
    check.end();
  });
  if (!ready) {
    throw new RelayStartupError(
      'Provider OAuth is unavailable. Start pnpm run serve:relay in a separate terminal and check PROVIDER_OAUTH_POLICY, TROGONAI_PROVIDER_RELAY_PORT and the Console origin.',
    );
  }
}
