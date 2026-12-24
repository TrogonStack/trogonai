import { request } from 'node:http';

export class RelayStartupError extends Error {}

export type ConsoleAuthMode = 'oidc' | 'trusted-proxy';

export function consoleListener(origin: string, env: NodeJS.ProcessEnv) {
  const authMode = env.TROGONAI_CONSOLE_AUTH_MODE ?? 'oidc';
  if (authMode !== 'oidc' && authMode !== 'trusted-proxy') {
    throw new RelayStartupError('Set TROGONAI_CONSOLE_AUTH_MODE to oidc or trusted-proxy.');
  }
  const relay = relayPort(env.TROGONAI_PROVIDER_RELAY_PORT, origin);
  const natsPort = env.TROGONAI_NATS_ADMINISTRATION_PORT;
  const natsAdministration = natsPort === undefined ? undefined : natsAdministrationPort(natsPort, origin, relay);
  const listen = env.TROGONAI_CONSOLE_LISTEN_PORT;
  if (
    listen !== undefined &&
    (authMode !== 'trusted-proxy' ||
      !/^[1-9]\d{0,4}$/.test(listen) ||
      Number(listen) > 65535 ||
      Number(listen) === relay)
  ) {
    throw new RelayStartupError(
      'TROGONAI_CONSOLE_LISTEN_PORT requires trusted-proxy mode and a valid port separate from the relay.',
    );
  }
  return {
    authMode,
    relayPort: relay,
    ...(natsAdministration === undefined ? {} : { natsAdministrationPort: natsAdministration }),
    port: Number(listen ?? (new URL(origin).port || 443)),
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

export function natsAdministrationPort(value: string | undefined, origin: string, relay: number) {
  const port = Number(value);
  if (
    !value ||
    !/^[1-9]\d{0,4}$/.test(value) ||
    port > 65535 ||
    port === Number(new URL(origin).port || 443) ||
    port === relay
  ) {
    throw new RelayStartupError(
      'Set TROGONAI_NATS_ADMINISTRATION_PORT to the Console-owned NATS Administration port, separate from the Console and provider relay ports.',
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
