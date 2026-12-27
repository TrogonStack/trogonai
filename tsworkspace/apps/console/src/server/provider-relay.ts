import { request } from 'node:http';

export class RelayStartupError extends Error {}

export type ConsoleAuthMode = 'oidc' | 'direct-oidc' | 'trusted-proxy';

export function consoleOrigin(value: string, mode: ConsoleAuthMode = 'oidc') {
  const url = new URL(value);
  if (url.protocol !== 'https:' || url.origin !== value || url.port === '0')
    throw new RelayStartupError('Expected a canonical HTTPS Console origin.');
  if (mode === 'direct-oidc') {
    if (
      !/\.[a-z][a-z0-9-]*$/.test(url.hostname) ||
      url.hostname.endsWith('.localhost') ||
      !url.hostname.split('.').every((label) => /^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$/.test(label))
    )
      throw new RelayStartupError('Hosted direct OIDC requires an HTTPS origin with a non-loopback DNS name.');
  } else if (mode !== 'trusted-proxy' && !['localhost', '127.0.0.1'].includes(url.hostname)) {
    throw new RelayStartupError('Local sign-in requires a loopback origin.');
  }
  return url;
}

export function consoleListener(origin: string, env: NodeJS.ProcessEnv) {
  const authMode = env.TROGONAI_CONSOLE_AUTH_MODE ?? 'oidc';
  if (authMode !== 'oidc' && authMode !== 'direct-oidc' && authMode !== 'trusted-proxy') {
    throw new RelayStartupError('Set TROGONAI_CONSOLE_AUTH_MODE to oidc, direct-oidc or trusted-proxy.');
  }
  const url = consoleOrigin(origin, authMode);
  const relay = relayPort(env.TROGONAI_PROVIDER_RELAY_PORT, origin);
  const listen = env.TROGONAI_CONSOLE_LISTEN_PORT;
  const hosted = authMode === 'direct-oidc';
  if (hosted && env.TROGONAI_SANDBOX_API_KEY_FILE)
    throw new RelayStartupError('TROGONAI_SANDBOX_API_KEY_FILE is only for local sign-in.');
  if (
    (hosted && (!listen || Number(listen) < 1024)) ||
    (listen !== undefined &&
      (authMode === 'oidc' || !/^[1-9]\d{0,4}$/.test(listen) || Number(listen) > 65535 || Number(listen) === relay))
  ) {
    throw new RelayStartupError(
      'Set TROGONAI_CONSOLE_LISTEN_PORT to a separate port from 1024 to 65535 for hosted sign-in. Leave it unset for local sign-in.',
    );
  }
  return {
    authMode,
    relayPort: relay,
    port: Number(listen ?? (url.port || 443)),
    host: hosted ? '0.0.0.0' : '127.0.0.1',
  } as const;
}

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
