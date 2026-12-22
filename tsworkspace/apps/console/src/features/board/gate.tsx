import { useMemo, type ReactNode } from 'react';

import { PageHeader } from '@/components/page-header';
import { Button } from '@/components/ui/button';
import { Card, CardContent } from '@/components/ui/card';
import { usePublicAuthConfig, useExternalSession } from '@/features/provider-settings/auth-config';

import { createBoardClient, type BoardClient } from './client';
import { BoardClientProvider } from './context';
import { BoardRestProvider, createBoardRest } from './rest';
import { useBoardStatus } from './status';

const messages = {
  loading: 'Checking the Board connection…',
  'not-configured': 'Board is not configured for this Console. Set TROGONAI_BOARD_UPSTREAM_URL on the Console server.',
  'credential-unavailable':
    'This Console has no Board credential configured. Sign-in at the Console or a trusted proxy supplies one; for local development set TROGONAI_BOARD_DEV_TOKEN.',
  error: 'The Board connection could not be checked. The Console server may still be starting.',
  signin: 'The proxy could not verify your session. Reload to sign in again.',
} as const;

type Notice = keyof typeof messages;

export function BoardNotice({ state }: { state: Notice }) {
  const loading = state === 'loading';
  return (
    <div className="flex flex-col gap-6">
      <PageHeader eyebrow="Board" title="Board" />
      <Card aria-label="Board connection" aria-busy={loading}>
        <CardContent className="py-4 text-sm">
          {loading ? (
            <p role="status">{messages.loading}</p>
          ) : (
            <div role="alert" className="flex flex-wrap items-center gap-3">
              <p>{messages[state]}</p>
              {state === 'signin' || state === 'error' ? (
                <Button type="button" variant="outline" onClick={() => window.location.reload()}>
                  Reload
                </Button>
              ) : null}
            </div>
          )}
        </CardContent>
      </Card>
    </div>
  );
}

function ClientScope({ sessionTag, children }: { sessionTag?: string; children: ReactNode }) {
  const client: BoardClient = useMemo(() => createBoardClient({ sessionTag }), [sessionTag]);
  const rest = useMemo(() => createBoardRest({ sessionTag }), [sessionTag]);
  return (
    <BoardClientProvider client={client}>
      <BoardRestProvider rest={rest}>{children}</BoardRestProvider>
    </BoardClientProvider>
  );
}

function ProxyScope({ issuer, children }: { issuer: string; children: ReactNode }) {
  const session = useExternalSession(issuer);
  if (session.kind === 'loading') return <BoardNotice state="loading" />;
  if (session.kind !== 'verified') return <BoardNotice state="signin" />;
  return <ClientScope sessionTag={session.identity.sessionTag}>{children}</ClientScope>;
}

function ProxyGate({ children }: { children: ReactNode }) {
  const auth = usePublicAuthConfig();
  if (auth.kind === 'loading') return <BoardNotice state="loading" />;
  if (auth.kind === 'error') return <BoardNotice state="error" />;
  const method = auth.config.spec.methods[0];
  if (method.kind !== 'trusted-proxy') return <BoardNotice state="credential-unavailable" />;
  return <ProxyScope issuer={method.spec.token.spec.issuer}>{children}</ProxyScope>;
}

// One state for everything the Board area needs before it can call the Board: the upstream is
// configured, the Console server holds or forwards a credential, and the user is signed in.
export function BoardGate({ children }: { children: ReactNode }) {
  const status = useBoardStatus();
  if (status.isPending) return <BoardNotice state="loading" />;
  if (status.isError) return <BoardNotice state="error" />;
  if (status.data.state !== 'ready') return <BoardNotice state={status.data.state} />;
  if (status.data.credentials === 'proxy') return <ProxyGate>{children}</ProxyGate>;
  return <ClientScope>{children}</ClientScope>;
}
