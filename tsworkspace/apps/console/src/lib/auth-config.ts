import { useEffect, useState } from 'react';
import { z } from 'zod';

import { readConsoleCapabilities } from '@/components/dashboard-capabilities';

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
        scopeSource: z.enum(['required', 'effective']),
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
  .strict()
  .refine(({ spec }) =>
    spec.session.kind === 'external'
      ? spec.methods.length === 1 && spec.methods[0].kind === 'trusted-proxy'
      : spec.methods.every((method) => method.kind === 'oidc'),
  );

export type PublicAuthConfig = z.infer<typeof publicAuthConfigSchema>;

function authRequest(path: string, signal?: AbortSignal) {
  return fetch(path, {
    credentials: 'same-origin',
    mode: 'same-origin',
    redirect: 'error',
    cache: 'no-store',
    signal,
  });
}

export async function loadPublicAuthConfig(signal?: AbortSignal): Promise<PublicAuthConfig> {
  const response = await authRequest(PUBLIC_AUTHENTICATION_PATH, signal);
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

const externalSession = z.strictObject({
  external: z.literal(true),
  issuer: z.string().url(),
  subject: z.string().refine((value) => value.trim().length > 0),
  principal: z.string().refine((value) => value.trim().length > 0),
  displayName: z.string().nullable(),
  sessionTag: z.string().regex(/^[A-Za-z0-9_-]+$/),
  expiresAtMs: z.number().int().positive(),
});

type ExternalSession = z.infer<typeof externalSession>;
export type VerifiedSession = {
  kind: 'verified';
  identity: ExternalSession;
  recheck: () => void;
  logout: (leaveSession: () => void) => void;
  invalidate: () => void;
};

export function useExternalSession(issuer: string, module: 'provider-settings' | 'workflows' = 'provider-settings') {
  const [state, setState] = useState<{ kind: 'loading' } | VerifiedSession | { kind: 'unavailable' }>({
    kind: 'loading',
  });

  useEffect(() => {
    let pending: AbortController | undefined;
    let current: ExternalSession | undefined;
    let expiry: number | undefined;
    const stop = () => {
      pending?.abort();
      window.clearTimeout(expiry);
      document.removeEventListener('visibilitychange', onVisible);
      window.removeEventListener('pageshow', restore);
    };
    const unavailable = () => {
      stop();
      setState({ kind: 'unavailable' });
    };
    const scheduleExpiry = () => {
      if (!current) return;
      const remaining = current.expiresAtMs - Date.now();
      if (remaining > 0) {
        expiry = window.setTimeout(scheduleExpiry, Math.min(2_147_483_647, remaining));
      } else if (document.hidden) {
        pending?.abort();
        setState({ kind: 'loading' });
      } else {
        // The ingress may already have refreshed the access token for this login.
        void verify();
      }
    };
    const verify = async (leaveSession?: () => void) => {
      pending?.abort();
      const request = new AbortController();
      pending = request;
      try {
        const response = await authRequest(
          '/auth/session',
          AbortSignal.any([request.signal, AbortSignal.timeout(15_000)]),
        );
        const session = response.ok ? externalSession.parse(await response.json()) : undefined;
        if (request.signal.aborted) return;
        if (
          !session ||
          session.issuer !== issuer ||
          session.expiresAtMs <= Date.now() ||
          (current && (session.sessionTag !== current.sessionTag || session.subject !== current.subject))
        ) {
          unavailable();
          return;
        }
        if (leaveSession) {
          leaveSession();
          window.location.assign('/oauth/logout');
          return;
        }
        await readConsoleCapabilities(AbortSignal.any([request.signal, AbortSignal.timeout(15_000)]), [module]);
        if (request.signal.aborted) return;
        if (session.expiresAtMs <= Date.now()) return unavailable();
        current = session;
        window.clearTimeout(expiry);
        scheduleExpiry();
        setState({
          kind: 'verified',
          identity: session,
          recheck,
          logout: verify,
          invalidate: unavailable,
        });
      } catch {
        if (!request.signal.aborted) unavailable();
      }
    };
    // Stable for the whole session, so callers can depend on it.
    const recheck = () => void verify();
    const onVisible = () => {
      if (!document.hidden) void verify();
    };
    const restore = (event: PageTransitionEvent) => {
      if (event.persisted) onVisible();
    };
    document.addEventListener('visibilitychange', onVisible);
    window.addEventListener('pageshow', restore);
    void verify();
    return stop;
  }, [issuer, module]);

  return state;
}
