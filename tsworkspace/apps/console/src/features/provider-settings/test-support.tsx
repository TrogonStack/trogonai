import { create, toBinary } from '@bufbuild/protobuf';
import { fireEvent, render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import {
  GetConnectionStatusResponseSchema,
  ListEligibleCredentialsResponseSchema,
  ProviderConnectionLifecycle,
  type GetConnectionStatusResponse,
} from '@trogonai/proto';
import { vi } from 'vitest';

import { PUBLIC_AUTHENTICATION_PATH, type PublicAuthConfig } from './auth-config';
import ProviderSettings from './provider-settings';

export const first = 'A'.repeat(43);
export const second = 'E'.repeat(43);

export const publicAuthConfig = {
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
          scopeSource: 'effective',
        },
      },
    ],
  },
} satisfies PublicAuthConfig;

const issuer = 'https://identity.example';
const method = {
  id: 'ingress',
  kind: 'trusted-proxy',
  spec: {
    token: { kind: 'oidc-jwt', spec: { issuer, audience: 'console', tokenSource: 'authorization-header' } },
  },
} as const;
export const proxyAuthConfig = {
  apiVersion: 'trogonai.dev/v1alpha1',
  kind: 'DashboardAuthentication',
  metadata: { name: 'console' },
  spec: {
    publicOrigin: 'https://console.example',
    session: { kind: 'external', spec: {} },
    methods: [method],
  },
} satisfies PublicAuthConfig;

export function proxyIdentity() {
  return {
    external: true,
    issuer,
    subject: 'viewer',
    principal: 'viewer',
    displayName: 'Console Viewer',
    sessionTag: 'opaque-tag',
    expiresAtMs: Date.now() + 60_000,
  };
}

export function stubProviderFetch(request: typeof fetch) {
  vi.stubGlobal('fetch', (input: RequestInfo | URL, init?: RequestInit) => {
    if (input === PUBLIC_AUTHENTICATION_PATH) return Promise.resolve(Response.json(publicAuthConfig));
    return request(input, init);
  });
}

export function mockSessionChange() {
  let invalidate!: () => void;
  vi.stubGlobal(
    'BroadcastChannel',
    class {
      set onmessage(callback: () => void) {
        invalidate = callback;
      }
      postMessage() {}
      close() {}
    },
  );
  return () => invalidate();
}

export function statusReply(overrides: Partial<GetConnectionStatusResponse> = {}) {
  const body = toBinary(
    GetConnectionStatusResponseSchema,
    create(GetConnectionStatusResponseSchema, {
      parentNodeId: 'project-a',
      connectionId: 'connection-a',
      lifecycle: ProviderConnectionLifecycle.ACTIVE,
      revision: 18446744073709551615n,
      ...overrides,
    }),
  );
  return new Response(Uint8Array.from(body), { headers: { 'content-type': 'application/proto' } });
}

export function success(...secretRefs: string[]) {
  const body = toBinary(
    ListEligibleCredentialsResponseSchema,
    create(ListEligibleCredentialsResponseSchema, { secretRefs }),
  );
  return new Response(Uint8Array.from(body), { headers: { 'content-type': 'application/proto' } });
}

export function failure(status: number, code: string) {
  return Response.json({ code, message: 'private upstream detail' }, { status });
}

export async function setup(provider: 'openai' | 'bedrock' = 'openai') {
  const user = userEvent.setup();
  const request = vi.fn<typeof fetch>();
  stubProviderFetch(request);
  render(<ProviderSettings />);
  await screen.findByRole('button', { name: 'Sign in' });
  if (provider === 'openai') fireEvent.click(screen.getByRole('button', { name: 'OpenAI Responses' }));
  const project = screen.getByRole('textbox', { name: 'Project ID' });
  const search = async (value = 'project-a') => {
    await user.clear(project);
    await user.type(project, value);
    await user.click(screen.getByRole('button', { name: 'Find credentials' }));
  };
  return { user, request, project, search };
}

export function pending() {
  let resolve!: (response: Response) => void;
  const response = new Promise<Response>((complete) => {
    resolve = complete;
  });
  return { response, resolve };
}
