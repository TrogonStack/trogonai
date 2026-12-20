import { expect, it } from 'vitest';

import { publicAuthConfigSchema } from '../features/provider-settings/auth-config';
import { composeAuthentication } from './compose-authentication';

const origin = 'https://localhost:8444';
const issuer = 'https://login.localhost:18447/realms/trogonai';

it('publishes only the direct OIDC client and session settings the Console expects', () => {
  const config = JSON.parse(composeAuthentication(origin, issuer)!);
  expect(publicAuthConfigSchema.parse(config)).toEqual(config);
  expect(config).toEqual({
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
  });
});

it('preserves configured loopback ports without assuming the demo defaults', () => {
  const publicOrigin = 'https://localhost:1024';
  const configured = 'https://login.localhost:65535/realms/trogonai';
  const { spec } = publicAuthConfigSchema.parse(JSON.parse(composeAuthentication(publicOrigin, configured)!));
  expect(spec.publicOrigin).toBe(publicOrigin);
  expect(spec.methods[0].spec).toMatchObject({ issuer: configured });
});

it('leaves discovery unavailable when the backend has no sign-in service', () => {
  expect(composeAuthentication(origin, undefined)).toBeUndefined();
});

it.each([
  null,
  '',
  true,
  { issuer },
  [[issuer]],
  'http://login.localhost:18447/realms/trogonai',
  'https://issuer.example:18447/realms/trogonai',
  'https://login.localhost/realms/trogonai',
  'https://login.localhost:1023/realms/trogonai',
  'https://login.localhost:65536/realms/trogonai',
  'https://login.localhost:01847/realms/trogonai',
  'https://login.localhost:18447/realms/other',
  'https://login.localhost:18447/other/../realms/trogonai',
  issuer + '?private=unexpected',
  issuer + '#unexpected',
])('rejects malformed or unrelated issuer input without echoing it (%#)', (value) => {
  expect(() => composeAuthentication(origin, value)).toThrow(/^Invalid Compose Console authentication configuration$/);
});

it.each([
  'http://localhost:8444',
  'https://console.example:8444',
  'https://localhost',
  'https://localhost:1023',
  'https://localhost:65536',
  'https://localhost:08444',
  origin + '/settings',
  origin + '?unexpected',
  origin + '#unexpected',
])('rejects noncanonical or nonlocal Console origins (%#)', (value) => {
  expect(() => composeAuthentication(value, issuer)).toThrow(/^Invalid Compose Console authentication configuration$/);
});
