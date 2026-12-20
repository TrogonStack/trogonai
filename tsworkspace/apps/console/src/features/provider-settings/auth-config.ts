import { useEffect, useState } from 'react';
import { z } from 'zod';

export const PUBLIC_AUTHENTICATION_PATH = '/.well-known/trogonai-authentication';

const metadataSchema = z.object({ name: z.string().min(1) }).strict();
const sessionSchema = z
  .discriminatedUnion('kind', [
    z.object({
      kind: z.literal('gateway'),
      spec: z
        .object({ maxAgeSeconds: z.number().int().positive(), idleTimeoutSeconds: z.number().int().positive() })
        .strict(),
    }),
    z.object({ kind: z.literal('external'), spec: z.object({}).strict() }),
  ])
  .readonly();
const oidcSchema = z
  .object({
    kind: z.literal('oidc'),
    spec: z
      .object({
        issuer: z.string().url(),
        clientId: z.string().min(1),
        callbackPath: z.string().startsWith('/'),
        scopes: z.array(z.string().min(1)).min(1),
        scopeSource: z.enum(['required', 'effective']).optional(),
      })
      .strict(),
  })
  .readonly();
const trustedProxySchema = z
  .object({
    kind: z.literal('trusted-proxy'),
    spec: z
      .object({
        token: z
          .object({
            kind: z.literal('oidc-jwt'),
            spec: z
              .object({
                issuer: z.string().url(),
                audience: z.string().min(1),
                tokenSource: z.literal('authorization-header'),
              })
              .strict(),
          })
          .strict(),
      })
      .strict(),
  })
  .readonly();

export const publicAuthConfigSchema = z
  .object({
    apiVersion: z.string().min(1),
    kind: z.literal('DashboardAuthentication'),
    metadata: metadataSchema,
    spec: z
      .object({
        publicOrigin: z.string().url(),
        session: sessionSchema,
        methods: z
          .array(
            z
              .object({
                id: z.string().min(1),
                label: z.string().min(1).optional(),
              })
              .and(z.discriminatedUnion('kind', [oidcSchema, trustedProxySchema])),
          )
          .min(1),
      })
      .strict(),
  })
  .strict();

export type PublicAuthConfig = z.infer<typeof publicAuthConfigSchema>;

export async function loadPublicAuthConfig(signal?: AbortSignal): Promise<PublicAuthConfig> {
  const response = await fetch(PUBLIC_AUTHENTICATION_PATH, {
    credentials: 'same-origin',
    mode: 'same-origin',
    redirect: 'error',
    cache: 'no-store',
    signal,
  });
  if (!response.ok) throw new Error(`Auth configuration request failed with ${response.status}`);
  const parsed = publicAuthConfigSchema.safeParse(await response.json());
  if (!parsed.success) throw new Error('Auth configuration response was invalid');
  return parsed.data;
}

export function usePublicAuthConfig() {
  const [state, setState] = useState<
    { kind: 'loading' } | { kind: 'loaded'; config: PublicAuthConfig } | { kind: 'error' }
  >({ kind: 'loading' });

  useEffect(() => {
    const controller = new AbortController();
    void loadPublicAuthConfig(controller.signal)
      .then((config) => setState({ kind: 'loaded', config }))
      .catch(() => {
        if (!controller.signal.aborted) setState({ kind: 'error' });
      });
    return () => controller.abort();
  }, []);

  return state;
}
