import { Code, ConnectError } from '@connectrpc/connect';
import { useCallback, useEffect, useRef, useState } from 'react';

import { Button } from '@/components/ui/button';
import { Card, CardContent, CardHeader, CardTitle } from '@/components/ui/card';
import { Label } from '@/components/ui/label';

import { runSessionTurn, validPrompt, type SessionAnswer } from './directory';
import {
  defaultSlot,
  disconnectPersonalAccount,
  readPersonalAccount,
  returnedAccountSlot,
  submitProviderCallback,
  type AccountProfile,
  type AccountSlot,
  type BoundAccount,
  type PersonalAccount,
} from './personal-account';
import { PersonalConsent } from './personal-consent';
import { SessionControls } from './session-controls';
import { sessionFailed } from './use-directory';

type Operation = 'checking' | 'disconnecting' | 'sending' | 'submitting';
type State =
  | { kind: Operation | 'unavailable' }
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

const failures = {
  checking: 'Could not check your personal account. Try again.',
  disconnecting: 'Disconnection could not be confirmed. Check your account before trying again.',
  submitting: 'Could not confirm sign-in. Check your account before trying again.',
};

async function checkAccount(slot: AccountSlot, signal: AbortSignal): Promise<State> {
  const account = await readPersonalAccount(slot, signal);
  return account ? { kind: 'checked', account } : { kind: 'unavailable' };
}

export function PersonalConnection({ onBack, requireSignIn }: { onBack: () => void; requireSignIn: () => void }) {
  const [initialSlot] = useState(() => returnedAccountSlot() ?? defaultSlot);
  const [slot, setSlot] = useState(initialSlot);
  const [profiles, setProfiles] = useState<AccountProfile[]>([]);
  const [state, setState] = useState<State>({ kind: 'checking' });
  const current = useRef<AbortController | null>(null);
  const run = useCallback(
    async (kind: Operation, operation: (signal: AbortSignal) => Promise<State>) => {
      current.current?.abort();
      const request = new AbortController();
      current.current = request;
      setState({ kind });
      try {
        const next = await operation(request.signal);
        if (request.signal.aborted) return;
        if (next.kind === 'checked') setProfiles(next.account.accounts ?? []);
        setState(next);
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
        setState({ kind: 'failed', message: failures[kind] });
      }
    },
    [requireSignIn],
  );

  const check = useCallback(
    (selected: AccountSlot) => {
      setSlot(selected);
      return run('checking', (signal) => checkAccount(selected, signal));
    },
    [run],
  );

  const submit = (value: string) =>
    run('submitting', async (signal) => {
      const returned = await submitProviderCallback(value, signal);
      signal.throwIfAborted();
      setSlot(returned);
      if (!profiles.some((entry) => entry.slot === returned)) setProfiles([]);
      return checkAccount(returned, signal);
    });

  useEffect(() => {
    void check(initialSlot);
    return () => current.current?.abort();
  }, [check, initialSlot]);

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
      return {
        kind: 'checked',
        account: {
          label: account.label,
          project: account.project,
          state: 'disconnected',
          slot: account.slot,
          accounts: account.accounts,
        },
      };
    });
  };

  const account = state.kind === 'checked' || state.kind === 'confirming' ? state.account : undefined;
  const busy =
    state.kind === 'submitting' ||
    state.kind === 'checking' ||
    state.kind === 'sending' ||
    state.kind === 'disconnecting';
  return (
    <Card>
      <CardHeader className="flex-wrap">
        <CardTitle>Personal account</CardTitle>
        <Button
          type="button"
          variant="outline"
          disabled={busy || state.kind === 'confirming'}
          onClick={() => check(slot)}
        >
          Check again
        </Button>
      </CardHeader>
      <CardContent className="flex flex-col gap-3 text-sm">
        {profiles.length > 1 ? (
          <div className="flex flex-col gap-2">
            <Label htmlFor="provider-account">Provider account</Label>
            <select
              className="border-input bg-card focus-visible:ring-ring h-9 w-full min-w-0 rounded-lg border px-2 focus-visible:ring-2"
              id="provider-account"
              value={slot}
              disabled={state.kind === 'confirming' || state.kind === 'disconnecting' || state.kind === 'submitting'}
              onChange={(event) => {
                const selected = profiles.find((entry) => entry.slot === event.currentTarget.value);
                if (selected) void check(selected.slot);
              }}
            >
              {profiles.map((profile) => (
                <option key={profile.slot} value={profile.slot}>
                  {profile.label}
                </option>
              ))}
            </select>
          </div>
        ) : null}
        {state.kind === 'submitting' ? <p role="status">Checking sign-in…</p> : null}
        {state.kind === 'checking' ? <p role="status">Checking your personal account…</p> : null}
        {state.kind === 'sending' ? <p role="status">Waiting for the Session response…</p> : null}
        {state.kind === 'disconnecting' ? <p role="status">Disconnecting your account…</p> : null}
        {state.kind === 'failed' ? (
          <p role="alert" className="text-danger-ink">
            {state.message}
          </p>
        ) : null}
        {state.kind === 'unavailable' ? <p role="status">Personal OAuth is unavailable for this account.</p> : null}
        {!profiles.length && slot !== defaultSlot && (state.kind === 'failed' || state.kind === 'unavailable') ? (
          <Button type="button" variant="outline" onClick={() => check(defaultSlot)}>
            Check default account
          </Button>
        ) : null}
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
        {state.kind === 'checked' && state.account.state !== 'active' ? (
          <PersonalConsent account={state.account} submit={submit} />
        ) : null}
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
          disabled={state.kind === 'sending' || state.kind === 'disconnecting' || state.kind === 'submitting'}
          onClick={onBack}
        >
          Back to project credentials
        </Button>
      </CardContent>
    </Card>
  );
}
