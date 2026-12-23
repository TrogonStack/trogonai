import { useQueryClient } from '@tanstack/react-query';
import { useMemo, useState, type FormEvent, type ReactNode } from 'react';

import { PageHeader } from '@/components/page-header';
import { Button } from '@/components/ui/button';
import { Card, CardContent } from '@/components/ui/card';
import { Input } from '@/components/ui/input';
import { usePublicAuthConfig, useExternalSession } from '@/features/provider-settings/auth-config';

import { createBoardClient, type BoardClient } from './client';
import { BoardClientProvider } from './context';
import { boardKeys } from './query-keys';
import { BoardRestProvider, createBoardRest } from './rest';
import { useBoardStatus, type BoardStatus } from './status';

const messages = {
  loading: 'Checking the Board connection…',
  'not-configured': 'Board is not configured for this Console. Set TROGONAI_BOARD_UPSTREAM_URL on the Console server.',
  'credential-unavailable':
    'This Console has no Board credential configured. Sign-in at the Console or a trusted proxy supplies one; for local development set TROGONAI_BOARD_DEV_TOKEN.',
  'sign-in-required': 'Your Board sign-in is no longer valid. Reload to sign in again.',
  error: 'The Board connection could not be checked. The Console server may still be starting.',
  signin: 'The proxy could not verify your session. Reload to sign in again.',
} as const;

type Notice = keyof typeof messages;

function BoardFrame({ label, busy, children }: { label: string; busy?: boolean; children: ReactNode }) {
  return (
    <div className="flex flex-col gap-6">
      <PageHeader eyebrow="Board" title="Board" />
      <Card aria-label={label} aria-busy={busy}>
        <CardContent className="py-4 text-sm">{children}</CardContent>
      </Card>
    </div>
  );
}

export function BoardNotice({ state }: { state: Notice }) {
  const loading = state === 'loading';
  return (
    <BoardFrame label="Board connection" busy={loading}>
      {loading ? (
        <p role="status">{messages.loading}</p>
      ) : (
        <div role="alert" className="flex flex-wrap items-center gap-3">
          <p>{messages[state]}</p>
          {state === 'signin' || state === 'sign-in-required' || state === 'error' ? (
            <Button type="button" variant="outline" onClick={() => window.location.reload()}>
              Reload
            </Button>
          ) : null}
        </div>
      )}
    </BoardFrame>
  );
}

function refreshStatus(queryClient: ReturnType<typeof useQueryClient>) {
  return queryClient.invalidateQueries({ queryKey: boardKeys.status() });
}

// Local development only. The token goes to the Console server, which keeps it behind an HttpOnly cookie; page
// JavaScript drops it as soon as the server has it.
function TokenPrompt() {
  const queryClient = useQueryClient();
  const [failed, setFailed] = useState(false);
  const [sending, setSending] = useState(false);

  async function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const form = event.currentTarget;
    const input = form.elements.namedItem('token') as HTMLInputElement;
    const token = input.value;
    input.value = '';
    setSending(true);
    setFailed(false);
    try {
      const response = await fetch('/board/token', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ token }),
        credentials: 'same-origin',
        mode: 'same-origin',
        redirect: 'error',
        cache: 'no-store',
      });
      if (response.status !== 204) throw new Error('Token refused');
      await refreshStatus(queryClient);
    } catch {
      setFailed(true);
    } finally {
      setSending(false);
    }
  }

  return (
    <BoardFrame label="Board access token">
      <form className="flex flex-col gap-3" onSubmit={submit}>
        <label className="flex flex-col gap-1">
          Access token (Local development only)
          <Input name="token" type="password" autoComplete="off" required />
        </label>
        {failed ? <p role="alert">The Console server did not accept that token. Paste a Board access token.</p> : null}
        <div>
          <Button type="submit" variant="outline" disabled={sending}>
            Use token
          </Button>
        </div>
      </form>
    </BoardFrame>
  );
}

// Names who Board sees, as the old Board page header did. Signing out of direct sign-in stays with the Console
// shell, which owns that session; a pasted local token is forgotten here because only this page holds it.
function SessionBar({ status }: { status: BoardStatus }) {
  const queryClient = useQueryClient();
  const [failed, setFailed] = useState(false);
  const [leaving, setLeaving] = useState(false);
  const token = status.credentials === 'token-entry';
  const identity = status.identity;

  async function forget() {
    setLeaving(true);
    setFailed(false);
    try {
      const response = await fetch('/board/token', {
        method: 'DELETE',
        credentials: 'same-origin',
        mode: 'same-origin',
        redirect: 'error',
        cache: 'no-store',
      });
      if (response.status !== 204) throw new Error('The token could not be forgotten.');
      queryClient.removeQueries({ queryKey: boardKeys.all, predicate: (query) => query.queryKey[1] !== 'status' });
      await refreshStatus(queryClient);
    } catch {
      setFailed(true);
    } finally {
      setLeaving(false);
    }
  }

  if (!token && !identity) return null;
  return (
    <div aria-label="Board session" className="flex flex-wrap items-center justify-end gap-3 text-sm">
      {token ? (
        <span>Local development token</span>
      ) : identity ? (
        <span title={identity.issuer}>{identity.displayName ?? identity.subject}</span>
      ) : null}
      {token ? (
        <Button type="button" variant="ghost" disabled={leaving} onClick={forget}>
          {failed ? 'Forget failed, retry' : 'Forget token'}
        </Button>
      ) : null}
    </div>
  );
}

function ClientScope({
  sessionTag,
  refreshOnRefusal,
  children,
}: {
  sessionTag?: string;
  refreshOnRefusal?: boolean;
  children: ReactNode;
}) {
  const queryClient = useQueryClient();
  const client: BoardClient = useMemo(
    () =>
      createBoardClient({
        sessionTag,
        // A refused credential re-reads the status, which turns the area into the sign-in or token prompt.
        onCredentialRefused: refreshOnRefusal ? () => void refreshStatus(queryClient) : undefined,
      }),
    [sessionTag, refreshOnRefusal, queryClient],
  );
  const rest = useMemo(
    () =>
      createBoardRest({
        sessionTag,
        onCredentialRefused: refreshOnRefusal ? () => void refreshStatus(queryClient) : undefined,
      }),
    [sessionTag, refreshOnRefusal, queryClient],
  );
  return (
    <BoardClientProvider client={client} sessionTag={sessionTag}>
      <BoardRestProvider rest={rest}>{children}</BoardRestProvider>
    </BoardClientProvider>
  );
}

// Keeps the sign-in this tab first showed. Once another one replaced it, the tab asks to reload instead of adopting the
// new person under what the old one was reading or writing.
function DirectScope({ status, children }: { status: BoardStatus; children: ReactNode }) {
  const [shown] = useState(status.sessionTag);
  if (status.sessionTag !== shown) return <BoardNotice state="sign-in-required" />;
  return (
    <div className="flex flex-col gap-2">
      <SessionBar status={status} />
      <ClientScope sessionTag={shown} refreshOnRefusal>
        {children}
      </ClientScope>
    </div>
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
  switch (status.data.state) {
    case 'not-configured':
      return <BoardNotice state="not-configured" />;
    case 'credential-unavailable':
      return <BoardNotice state="credential-unavailable" />;
    case 'sign-in-required':
      return <BoardNotice state="sign-in-required" />;
    case 'token-required':
      return <TokenPrompt />;
    case 'ready':
      break;
  }
  if (status.data.credentials === 'proxy') return <ProxyGate>{children}</ProxyGate>;
  if (status.data.credentials === 'session' || status.data.credentials === 'token-entry') {
    return <DirectScope status={status.data}>{children}</DirectScope>;
  }
  return <ClientScope>{children}</ClientScope>;
}
