import { Code, ConnectError } from '@connectrpc/connect';
import { useCallback, useEffect, useRef, useState, type RefObject } from 'react';

import { Button } from '@/components/ui/button';
import { Card, CardContent, CardHeader, CardTitle } from '@/components/ui/card';

import type { PlanAnswer } from './chatgpt-plan';
import { runSessionTurn, sessionRequest, validPrompt, type SessionAnswer, type SessionRequest } from './directory';
import { ManagedPrompt } from './managed-prompt';
import { EventLedger } from './optional-panels';
import {
  cancelLocalSignIn,
  defaultSlot,
  disconnectPersonalAccount,
  readPersonalAccount,
  returnedAccountSlot,
  submitProviderCallback,
  testGatewayAccount,
  type AccountProfile,
  type AccountSlot,
  type BoundAccount,
  type PersonalAccount,
} from './personal-account';
import { PersonalConsent } from './personal-consent';
import { PersonalPicker } from './personal-picker';
import { SessionControls } from './session-controls';
import { sessionFailed } from './use-directory';

type Operation = 'cancelling' | 'checking' | 'disconnecting' | 'sending' | 'submitting' | 'testing';
type State =
  | { kind: Operation | 'unavailable' }
  | { kind: 'checked'; account: PersonalAccount; answer?: SessionAnswer; gatewayAnswer?: PlanAnswer }
  | { kind: 'confirming'; account: BoundAccount }
  | { kind: 'failed'; message: string };

const messages = {
  available: 'Connect your provider account to use it in an authorized Session.',
  pending: 'Authorization is pending. Finish signing in with your provider.',
  active: 'Connected. Session access is checked separately.',
  reconnect: 'Sign in with the same provider account to restore access.',
  disconnected: 'Disconnected. Connect again to use your account.',
};

const localMessages = {
  available: 'Connect with OpenRouter to verify your account.',
  pending: 'Finish signing in with OpenRouter or cancel to start over.',
  active: 'Connected. Select Check again to verify your key with OpenRouter.',
  disconnected: 'Disconnected from this browser.',
  reconnect:
    'This connection can only be removed. It was saved before TrogonAI recorded service permissions, or an earlier disconnect did not finish. Disconnect the account, then reconnect with OpenRouter to grant access.',
};

const localErrors = {
  denied: 'OpenRouter sign-in was declined. You can try again.',
  expired: 'Your sign-in or local connection expired. Connect again to continue.',
  failed: 'OpenRouter could not verify the connection. Try signing in again.',
};

const failures = {
  cancelling: 'Could not confirm cancellation. Check your account before trying again.',
  checking: 'Could not check your personal account. Try again.',
  disconnecting: 'Disconnection could not be confirmed. Check your account before trying again.',
  submitting: 'Could not confirm sign-in. Check your account before trying again.',
  testing: 'Could not confirm the gateway response. This request may count toward your usage limits.',
};

async function checkAccount(slot: AccountSlot, request: SessionRequest, local: boolean): Promise<State> {
  const account = await readPersonalAccount(slot, request, local);
  return account ? { kind: 'checked', account } : { kind: 'unavailable' };
}

type ConnectionProps =
  | { local: true; sessionTag?: never; onBack?: never; requireSignIn?: never; awaitingConsent?: never }
  | {
      local?: false;
      sessionTag?: string;
      onBack: () => void;
      requireSignIn: () => void;
      awaitingConsent: RefObject<boolean>;
    };

export function PersonalConnection({
  local = false,
  sessionTag,
  onBack,
  requireSignIn,
  awaitingConsent,
}: ConnectionProps) {
  const [initialSlot] = useState(() => returnedAccountSlot() ?? defaultSlot);
  const [slot, setSlot] = useState(initialSlot);
  const [profiles, setProfiles] = useState<AccountProfile[]>([]);
  const [state, setState] = useState<State>({ kind: 'checking' });
  const current = useRef<AbortController | null>(null);
  const run = useCallback(
    async (kind: Operation, operation: (request: SessionRequest) => Promise<State>) => {
      current.current?.abort();
      const request = new AbortController();
      current.current = request;
      setState({ kind });
      try {
        const next = await operation(sessionRequest(request.signal, sessionTag));
        if (request.signal.aborted) return;
        if (next.kind === 'checked') setProfiles(next.account.accounts ?? []);
        setState(next);
      } catch (error) {
        if (request.signal.aborted) return;
        if (kind === 'sending') {
          const result = sessionFailed(error);
          if (result.kind === 'sign-in') requireSignIn?.();
          else setState({ kind: 'failed', message: result.message });
          return;
        }
        if (kind === 'testing' && ConnectError.from(error).code === Code.Aborted) {
          setState({ kind: 'failed', message: 'The account changed. Select Check again before sending a new prompt.' });
          return;
        }
        if (requireSignIn && ConnectError.from(error).code === Code.Unauthenticated) {
          requireSignIn();
          return;
        }
        setState({ kind: 'failed', message: failures[kind] });
      }
    },
    [requireSignIn, sessionTag],
  );

  const check = useCallback(
    (selected: AccountSlot) => {
      setSlot(selected);
      return run('checking', (request) => checkAccount(selected, request, local));
    },
    [run, local],
  );

  const submit = (value: string) =>
    run('submitting', async (request) => {
      const returned = await submitProviderCallback(value, request);
      request.signal.throwIfAborted();
      setSlot(returned);
      if (!profiles.some((entry) => entry.slot === returned)) setProfiles([]);
      return checkAccount(returned, request, local);
    });

  useEffect(() => {
    void check(initialSlot);
    return () => current.current?.abort();
  }, [check, initialSlot]);

  const cancel = () =>
    run('cancelling', async (request) => {
      await cancelLocalSignIn(slot, request);
      request.signal.throwIfAborted();
      return checkAccount(slot, request, local);
    });

  const send = (prompt: string) => {
    if (local || state.kind !== 'checked' || state.answer || state.account.state !== 'active' || !validPrompt(prompt))
      return;
    const { account } = state;
    if (account.gatewayModel) {
      if (state.gatewayAnswer) return;
      return run('testing', async (request) => ({
        kind: 'checked',
        account,
        gatewayAnswer: await testGatewayAccount(account, prompt, request),
      }));
    }
    if (typeof globalThis.crypto?.randomUUID !== 'function') {
      setState({ kind: 'failed', message: 'Sending a prompt requires a secure browser connection.' });
      return;
    }
    const turn = {
      parentNodeId: account.project,
      connectionId: account.connectionId,
      expectedRevision: account.revision,
      turnId: crypto.randomUUID(),
      prompt,
    };
    return run('sending', async (request) => ({
      kind: 'checked',
      account,
      answer: await runSessionTurn(turn, request),
    }));
  };

  const disconnect = () => {
    if (state.kind !== 'confirming') return;
    const { account } = state;
    return run('disconnecting', async (request) => {
      await disconnectPersonalAccount(account, request);
      return {
        kind: 'checked',
        account: {
          label: account.label,
          project: account.project,
          state: 'disconnected',
          slot: account.slot,
          accounts: account.accounts,
          authorizationOrigin: account.authorizationOrigin,
        },
      };
    });
  };

  const account = state.kind === 'checked' || state.kind === 'confirming' ? state.account : undefined;
  const requiresReconnection = local && account?.state === 'reconnect';
  const provider = profiles.find((entry) => entry.slot === slot)?.provider;
  const busy =
    state.kind === 'cancelling' ||
    state.kind === 'submitting' ||
    state.kind === 'checking' ||
    state.kind === 'sending' ||
    state.kind === 'testing' ||
    state.kind === 'disconnecting';
  return (
    <Card>
      <CardHeader className="flex-wrap">
        <CardTitle>Personal account</CardTitle>
        {!requiresReconnection && (
          <Button
            type="button"
            variant="outline"
            disabled={busy || state.kind === 'confirming'}
            onClick={() => check(slot)}
          >
            Check again
          </Button>
        )}
      </CardHeader>
      <CardContent className="flex flex-col gap-3 text-sm">
        <PersonalPicker
          profiles={profiles}
          slot={slot}
          disabled={
            state.kind === 'confirming' ||
            state.kind === 'disconnecting' ||
            state.kind === 'cancelling' ||
            state.kind === 'submitting'
          }
          select={check}
        />
        {state.kind === 'cancelling' ? <p role="status">Cancelling sign-in…</p> : null}
        {state.kind === 'submitting' ? <p role="status">Checking sign-in…</p> : null}
        {state.kind === 'checking' ? <p role="status">Checking your personal account…</p> : null}
        {state.kind === 'testing' ? <p role="status">Waiting for the LLM Gateway response…</p> : null}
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
            {!local && (
              <p className="font-medium break-all">
                <bdi>{account.label}</bdi> · Project <bdi>{account.project}</bdi>
              </p>
            )}
            {'localError' in account ? (
              <p role="alert" className="text-danger-ink">
                {localErrors[account.localError]}
              </p>
            ) : (
              <p role="status" className="text-muted-foreground">
                {!local && account.state === 'active' && account.gatewayModel
                  ? 'Connected. TrogonAI keeps this provider connection when you sign out of the Console.'
                  : (local ? localMessages : messages)[account.state]}
              </p>
            )}
          </div>
        ) : null}
        {state.kind === 'checked' && state.account.state !== 'active' && !requiresReconnection ? (
          <PersonalConsent
            key={state.account.slot}
            account={state.account}
            sessionTag={sessionTag}
            submit={submit}
            cancel={local ? cancel : undefined}
            awaitingConsent={awaitingConsent}
            onUpdate={(latest) => {
              setProfiles(latest.accounts ?? []);
              setState({ kind: 'checked', account: latest });
            }}
            requireSignIn={requireSignIn}
          />
        ) : null}
        {!local && state.kind === 'checked' && account?.state === 'active' ? (
          account.gatewayModel ? (
            <ManagedPrompt model={account.gatewayModel} answer={state.gatewayAnswer} sendPrompt={send} />
          ) : (
            <SessionControls answer={state.answer} sendPrompt={send} />
          )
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
              Disconnect {provider ? <bdi>{provider} · </bdi> : null}
              <bdi>{state.account.label}</bdi>
              {local ? (
                ' from this browser? Your OpenRouter key will remain valid until it expires or you revoke it.'
              ) : (
                <>
                  {' '}
                  from project <bdi>{state.account.project}</bdi>? Sessions using this connection will lose access.
                  {state.account.state === 'active' && state.account.gatewayModel
                    ? ' The LLM Gateway will also lose access to this account.'
                    : null}
                </>
              )}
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
        {local && (
          <EventLedger
            key={`ledger:${slot}`}
            provider="provider"
            slot={slot}
            connectionId={
              account?.state === 'active' || account?.state === 'reconnect' ? account.connectionId : undefined
            }
          />
        )}
        {onBack && (
          <Button
            type="button"
            className="self-start"
            variant="ghost"
            disabled={
              state.kind === 'testing' ||
              state.kind === 'sending' ||
              state.kind === 'disconnecting' ||
              state.kind === 'submitting'
            }
            onClick={onBack}
          >
            Back to project credentials
          </Button>
        )}
      </CardContent>
    </Card>
  );
}
