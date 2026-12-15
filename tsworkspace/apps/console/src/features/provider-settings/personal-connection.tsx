import { Code, ConnectError } from '@connectrpc/connect';
import { useCallback, useEffect, useRef, useState } from 'react';

import { Button } from '@/components/ui/button';
import { Card, CardContent, CardHeader, CardTitle } from '@/components/ui/card';

import { runSessionTurn, validPrompt, type SessionAnswer } from './directory';
import {
  disconnectPersonalAccount,
  readPersonalAccount,
  type BoundAccount,
  type PersonalAccount,
} from './personal-account';
import { SessionControls } from './session-controls';
import { sessionFailed } from './use-directory';

type State =
  | { kind: 'checking' | 'disconnecting' | 'sending' | 'unavailable' }
  | { kind: 'checked'; account: PersonalAccount; answer?: SessionAnswer }
  | { kind: 'confirming'; account: BoundAccount }
  | { kind: 'failed'; message: string };

const messages = {
  available: 'Connect your provider account to use it in an authorized Session.',
  pending: 'Authorization is pending. Finish signing in with your provider, then check again.',
  active: 'Connected. Session access is checked separately.',
  reconnect: 'Sign in with the same provider account to restore access.',
  disconnected: 'Disconnected. Connect again to use your account.',
};

function ConsentForm({ reconnect }: { reconnect?: BoundAccount }) {
  return (
    <form action={reconnect ? '/auth/provider/reconnect' : '/auth/provider/connect'} method="post">
      {reconnect ? (
        <>
          <input type="hidden" name="connectionId" value={reconnect.connectionId} />
          <input type="hidden" name="revision" value={reconnect.revision.toString()} />
        </>
      ) : null}
      <Button type="submit">{reconnect ? 'Reconnect with OAuth' : 'Connect with OAuth'}</Button>
    </form>
  );
}

export function PersonalConnection({ onBack, requireSignIn }: { onBack: () => void; requireSignIn: () => void }) {
  const [state, setState] = useState<State>({ kind: 'checking' });
  const current = useRef<AbortController | null>(null);
  const run = useCallback(
    async (kind: 'checking' | 'disconnecting' | 'sending', operation: (signal: AbortSignal) => Promise<State>) => {
      current.current?.abort();
      const request = new AbortController();
      current.current = request;
      setState({ kind });
      try {
        const next = await operation(request.signal);
        if (!request.signal.aborted) setState(next);
      } catch (error) {
        if (request.signal.aborted) return;
        if (kind === 'sending') {
          const result = sessionFailed(error);
          if (result.kind === 'sign-in') requireSignIn();
          else setState({ kind: 'failed', message: result.message });
          return;
        }
        if (ConnectError.from(error).code === Code.Unauthenticated) {
          requireSignIn();
          return;
        }
        setState({
          kind: 'failed',
          message:
            kind === 'checking'
              ? 'Could not check your personal account. Try again.'
              : 'Disconnection could not be confirmed. Check your account before trying again.',
        });
      }
    },
    [requireSignIn],
  );

  const check = useCallback(
    () =>
      run('checking', async (signal) => {
        const account = await readPersonalAccount(signal);
        return account ? { kind: 'checked', account } : { kind: 'unavailable' };
      }),
    [run],
  );

  useEffect(() => {
    void check();
    return () => current.current?.abort();
  }, [check]);

  const send = (prompt: string) => {
    if (state.kind !== 'checked' || state.answer || state.account.state !== 'active' || !validPrompt(prompt)) return;
    if (typeof globalThis.crypto?.randomUUID !== 'function') {
      setState({ kind: 'failed', message: 'Sending a prompt requires a secure browser connection.' });
      return;
    }
    const { account } = state;
    const turn = {
      parentNodeId: account.project,
      connectionId: account.connectionId,
      expectedRevision: account.revision,
      turnId: crypto.randomUUID(),
      prompt,
    };
    return run('sending', async (signal) => ({
      kind: 'checked',
      account,
      answer: await runSessionTurn(turn, signal),
    }));
  };

  const disconnect = () => {
    if (state.kind !== 'confirming') return;
    const { account } = state;
    return run('disconnecting', async (signal) => {
      await disconnectPersonalAccount(account, signal);
      return { kind: 'checked', account: { label: account.label, project: account.project, state: 'disconnected' } };
    });
  };

  const account = state.kind === 'checked' || state.kind === 'confirming' ? state.account : undefined;
  const busy = state.kind === 'checking' || state.kind === 'sending' || state.kind === 'disconnecting';
  return (
    <Card>
      <CardHeader className="flex-wrap">
        <CardTitle>Personal account</CardTitle>
        <Button type="button" variant="outline" disabled={busy || state.kind === 'confirming'} onClick={check}>
          Check again
        </Button>
      </CardHeader>
      <CardContent className="flex flex-col gap-3 text-sm">
        {state.kind === 'checking' ? <p role="status">Checking your personal account…</p> : null}
        {state.kind === 'sending' ? <p role="status">Waiting for the Session response…</p> : null}
        {state.kind === 'disconnecting' ? <p role="status">Disconnecting your account…</p> : null}
        {state.kind === 'failed' ? (
          <p role="alert" className="text-danger-ink">
            {state.message}
          </p>
        ) : null}
        {state.kind === 'unavailable' ? <p role="status">Personal OAuth is unavailable for this account.</p> : null}
        {account ? (
          <div className="flex flex-col gap-1">
            <p className="font-medium break-all">
              <bdi>{account.label}</bdi> · Project <bdi>{account.project}</bdi>
            </p>
            <p role="status" className="text-muted-foreground">
              {messages[account.state]}
            </p>
          </div>
        ) : null}
        {state.kind === 'checked' && (account?.state === 'available' || account?.state === 'disconnected') ? (
          <ConsentForm />
        ) : null}
        {state.kind === 'checked' && account?.state === 'reconnect' ? <ConsentForm reconnect={account} /> : null}
        {state.kind === 'checked' && account?.state === 'active' ? (
          <SessionControls answer={state.answer} sendPrompt={send} />
        ) : null}
        {state.kind === 'checked' && (account?.state === 'active' || account?.state === 'reconnect') ? (
          <Button
            type="button"
            variant="destructive"
            className="self-start"
            onClick={() => setState({ kind: 'confirming', account })}
          >
            Disconnect account
          </Button>
        ) : null}
        {state.kind === 'confirming' ? (
          <div
            role="group"
            aria-label="Confirm disconnection"
            className="border-danger/40 flex flex-col gap-3 rounded-lg border p-3"
          >
            <p id="disconnect-warning">
              Disconnect <bdi>{state.account.label}</bdi> from project <bdi>{state.account.project}</bdi>? Sessions
              using this connection will lose access.
            </p>
            <div className="flex flex-wrap gap-2">
              <Button
                type="button"
                variant="outline"
                onClick={() => setState({ kind: 'checked', account: state.account })}
              >
                Cancel
              </Button>
              <Button type="button" variant="danger" aria-describedby="disconnect-warning" onClick={disconnect}>
                Confirm disconnection
              </Button>
            </div>
          </div>
        ) : null}
        <Button
          type="button"
          className="self-start"
          variant="ghost"
          disabled={state.kind === 'sending' || state.kind === 'disconnecting'}
          onClick={onBack}
        >
          Back to project credentials
        </Button>
      </CardContent>
    </Card>
  );
}
