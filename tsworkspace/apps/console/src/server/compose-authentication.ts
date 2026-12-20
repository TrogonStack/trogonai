import type { PublicAuthConfig } from '../features/provider-settings/auth-config.ts';

function validPort(port: string | undefined) {
  return Number(port) >= 1024 && Number(port) <= 65535;
}

// Older Compose backends report only the issuer at /ready. The public client
// and session lifetime are fixed by the demo's ConsoleIdentity configuration.
export function composeAuthentication(origin: string, issuer: unknown): string | undefined {
  if (issuer === undefined) return undefined;
  if (
    typeof origin !== 'string' ||
    typeof issuer !== 'string' ||
    !validPort(/^https:\/\/localhost:([1-9]\d{3,4})$/.exec(origin)?.[1]) ||
    !validPort(/^https:\/\/login\.localhost:([1-9]\d{3,4})\/realms\/trogonai$/.exec(issuer)?.[1])
  ) {
    throw new Error('Invalid Compose Console authentication configuration');
  }

  return JSON.stringify({
    apiVersion: 'trogonai.dev/v1alpha1',
    kind: 'DashboardAuthentication',
    metadata: { name: 'console' },
    spec: {
      publicOrigin: origin,
      session: { kind: 'gateway', spec: { maxAgeSeconds: 3600, idleTimeoutSeconds: 3600 } },
      methods: [
        {
          id: 'oidc',
          kind: 'oidc',
          spec: {
            issuer,
            clientId: 'trogonai-console',
            callbackPath: '/auth/callback',
            scopes: ['openid'],
            scopeSource: 'effective',
          },
        },
      ],
    },
  } satisfies PublicAuthConfig);
}
