import { useQueryClient } from '@tanstack/react-query';
import { useCallback, useMemo, useState, type FormEvent, type ReactNode } from 'react';

import { PageHeader } from '@/components/page-header';
import { Button } from '@/components/ui/button';
import { Card, CardContent } from '@/components/ui/card';
import { Input } from '@/components/ui/input';
import {
  usePublicAuthConfig,
  useExternalSession,
  type VerifiedSession,
} from '@/features/provider-settings/auth-config';

import { createBoardClient, type BoardSessionEvents } from './client';
import { BoardClientProvider } from './context';
import { boardKeys } from './query-keys';
import { BoardRestProvider, createBoardRest } from './rest';
import { useBoardStatus, type BoardStatus } from './status';

const messages = {
  loading: 'Checking the Board connection…',
  'signing-out': 'Signing out…',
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
  const loading = state === 'loading' || state === 'signing-out';
  return (
    <BoardFrame label="Board connection" busy={loading}>
      {loading ? (
        <p role="status">{messages[state]}</p>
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

function forgetBoardData(queryClient: ReturnType<typeof useQueryClient>) {
  queryClient.removeQueries({ queryKey: boardKeys.all, predicate: (query) => query.queryKey[1] !== 'status' });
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

function SessionBar({ name, issuer, children }: { name: string; issuer?: string; children?: ReactNode }) {
  return (
    <div aria-label="Board session" className="flex flex-wrap items-center justify-end gap-3 text-sm">
      <span title={issuer}>{name}</span>
      {children}
    </div>
  );
}

// Names who Board sees, as the old Board page header did.
function IdentityBar({
  identity,
  children,
}: {
  identity: { issuer: string; subject: string; displayName?: string | null };
  children?: ReactNode;
}) {
  return (
    <SessionBar name={identity.displayName ?? identity.subject} issuer={identity.issuer}>
      {children}
    </SessionBar>
  );
}

// A pasted local token is forgotten here because only this page holds it.
function TokenBar() {
  const queryClient = useQueryClient();
  const [failed, setFailed] = useState(false);
  const [leaving, setLeaving] = useState(false);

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
      forgetBoardData(queryClient);
      await refreshStatus(queryClient);
    } catch {
      setFailed(true);
    } finally {
      setLeaving(false);
    }
  }

  return (
    <SessionBar name="Local development token">
      <Button type="button" variant="ghost" disabled={leaving} onClick={forget}>
        {failed ? 'Forget failed, retry' : 'Forget token'}
      </Button>
    </SessionBar>
  );
}

function ClientScope({
  sessionTag,
  onCredentialRefused,
  onConflict,
  children,
}: { sessionTag?: string; children: ReactNode } & BoardSessionEvents) {
  const [client, rest] = useMemo(() => {
    const options = { sessionTag, onCredentialRefused, onConflict };
    return [createBoardClient(options), createBoardRest(options)];
  }, [sessionTag, onCredentialRefused, onConflict]);
  return (
    <BoardClientProvider client={client} sessionTag={sessionTag}>
      <BoardRestProvider rest={rest}>{children}</BoardRestProvider>
    </BoardClientProvider>
  );
}

// Keeps the sign-in this tab first showed. Once another one replaced it, the tab asks to reload instead of adopting the
// new person under what the old one was reading or writing. Token entry names no session, so a new token just works.
function StatusScope({ status, children }: { status: BoardStatus; children: ReactNode }) {
  const queryClient = useQueryClient();
  const [shown] = useState(status.sessionTag);
  // A refused credential re-reads the status, which turns the area into the sign-in or token prompt.
  const refresh = useCallback(() => void refreshStatus(queryClient), [queryClient]);
  if (status.sessionTag !== shown) return <BoardNotice state="sign-in-required" />;
  return (
    <div className="flex flex-col gap-2">
      {status.credentials === 'token-entry' ? (
        <TokenBar />
      ) : status.identity ? (
        <IdentityBar identity={status.identity} />
      ) : null}
      <ClientScope sessionTag={shown} onCredentialRefused={refresh}>
        {children}
      </ClientScope>
    </div>
  );
}

// The ingress owns this session, so the page can only recheck it, stop using it or leave through the ingress.
function ProxyScope({ issuer, children }: { issuer: string; children: ReactNode }) {
  const queryClient = useQueryClient();
  const session = useExternalSession(issuer);
  const [refused, setRefused] = useState(false);
  const [left, setLeft] = useState<VerifiedSession>();
  const invalidate = session.kind === 'verified' ? session.invalidate : undefined;
  const refuse = useCallback(() => {
    setRefused(true);
    invalidate?.();
  }, [invalidate]);
  if (refused) return <BoardNotice state="sign-in-required" />;
  if (session.kind === 'loading') return <BoardNotice state="loading" />;
  if (session.kind !== 'verified') return <BoardNotice state="signin" />;
  if (session === left) return <BoardNotice state="signing-out" />;
  const leave = () => {
    forgetBoardData(queryClient);
    setLeft(session);
  };
  return (
    <div className="flex flex-col gap-2">
      <IdentityBar identity={session.identity}>
        <Button type="button" variant="ghost" onClick={() => session.logout(leave)}>
          Sign out
        </Button>
      </IdentityBar>
      <ClientScope sessionTag={session.identity.sessionTag} onCredentialRefused={refuse} onConflict={session.recheck}>
        {children}
      </ClientScope>
    </div>
  );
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
  if (status.data.credentials === 'server') return <ClientScope>{children}</ClientScope>;
  return <StatusScope status={status.data}>{children}</StatusScope>;
}
