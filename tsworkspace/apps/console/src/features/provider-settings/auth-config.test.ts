import { afterEach, expect, it, vi } from 'vitest';

import { loadPublicAuthConfig, PUBLIC_AUTHENTICATION_PATH } from './auth-config';

const config = {
  apiVersion: 'trogonai.dev/v1alpha1',
  kind: 'DashboardAuthentication',
  metadata: { name: 'console' },
  spec: {
    publicOrigin: 'https://console.example',
    session: { kind: 'gateway', spec: { maxAgeSeconds: 3600, idleTimeoutSeconds: 3600 } },
    methods: [
      {
        id: 'oidc',
        kind: 'oidc',
        spec: {
          issuer: 'https://identity.example',
          clientId: 'console',
          callbackPath: '/auth/callback',
          scopes: ['openid'],
        },
      },
    ],
  },
};

afterEach(() => vi.unstubAllGlobals());

it('loads the public authentication configuration from the same origin', async () => {
  const fetch = vi
    .fn<typeof globalThis.fetch>()
    .mockResolvedValue(
      new Response(JSON.stringify(config), { status: 200, headers: { 'content-type': 'application/json' } }),
    );
  vi.stubGlobal('fetch', fetch);

  await expect(loadPublicAuthConfig()).resolves.toEqual(config);
  expect(fetch).toHaveBeenCalledExactlyOnceWith(PUBLIC_AUTHENTICATION_PATH, {
    credentials: 'same-origin',
    mode: 'same-origin',
    redirect: 'error',
    cache: 'no-store',
    signal: undefined,
  });
});

it.each(['required', 'effective'])('accepts %s scopes from the public contract', async (scopeSource) => {
  const method = config.spec.methods[0];
  const methods = [{ ...method, spec: { ...method.spec, scopeSource } }];
  const document = { ...config, spec: { ...config.spec, methods } };
  vi.stubGlobal('fetch', vi.fn().mockResolvedValue(Response.json(document)));

  await expect(loadPublicAuthConfig()).resolves.toEqual(document);
});

it('rejects credential-bearing fields from the browser projection', async () => {
  const fetch = vi.fn<typeof globalThis.fetch>().mockResolvedValue(
    new Response(
      JSON.stringify({
        ...config,
        spec: {
          ...config.spec,
          methods: [{ ...config.spec.methods[0], spec: { ...config.spec.methods[0].spec, clientSecretRef: 'secret' } }],
        },
      }),
      { status: 200 },
    ),
  );
  vi.stubGlobal('fetch', fetch);

  await expect(loadPublicAuthConfig()).rejects.toThrow('invalid');
});
