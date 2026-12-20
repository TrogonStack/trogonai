import { ExternalLinkIcon, LockKeyholeIcon, SendIcon, SquareIcon } from 'lucide-react';
import { useCallback, useEffect, useRef, useState } from 'react';

import { ProviderAvatar } from '@/components/provider-avatar';
import { Button } from '@/components/ui/button';
import { Card, CardContent, CardFooter, CardHeader, CardTitle } from '@/components/ui/card';
import { Label } from '@/components/ui/label';
import { Segmented } from '@/components/ui/segmented';
import { Textarea } from '@/components/ui/textarea';

import { deploymentKey } from '../../plan-deployment';
import {
  clearPlan,
  promptAuthErrors,
  readPlan,
  refreshPlanModels,
  testPlan,
  type ChatGPTSlot,
  type PlanAnswer,
  type PlanStatus,
} from './chatgpt-plan';
import { EventLedger } from './event-ledger';
import { RequestTraces } from './request-traces';

const defaultPrompt = 'Reply with the word ready.';
const slots = [
  { value: 'personal', label: 'Personal' },
  { value: 'work', label: 'Work' },
] as const;
const signInErrors = {
  workspace:
    'ChatGPT denied access to this workspace. Choose the workspace you originally connected or switch accounts.',
  timeout: 'ChatGPT sign-in did not finish in time. Check the sign-in tab for details.',
  cancelled: 'ChatGPT sign-in was cancelled.',
  changed: 'The registration changed. Review the account and deployment before continuing.',
  registration: 'The Console could not read or save this ChatGPT registration. Check the local Console data directory.',
  mismatch: 'Sign in with the ChatGPT account you previously used here, or switch between Personal and Work.',
  busy: 'A sign-in is already in progress for this account. Finish or cancel it in the other window.',
  denied: 'Sign-in was declined. You can try again.',
  failed: 'Could not verify this ChatGPT account. Try signing in again.',
  expired: 'Your ChatGPT connection expired. Sign in again.',
  scope: 'This account did not grant access to ChatGPT plan usage.',
  unavailable: 'ChatGPT sign-in is unavailable. Try again later.',
};
const limitErrors = {
  quota: 'ChatGPT reported insufficient credits or quota. Check your plan balance before retrying.',
  'usage-limit': 'You reached your ChatGPT plan usage limit. Check when your allowance resets.',
  'rate-limit': 'ChatGPT is limiting requests. Try again later.',
  'payment-required': 'ChatGPT requires payment for this request. Check your billing settings.',
};
const modelErrors = {
  ...limitErrors,
  'auth-recovered': 'Access was restored. Check the connection to load your models.',
  'auth-unavailable': promptAuthErrors['auth-unavailable'],
  'auth-rejected': 'ChatGPT declined the model list request after a retry. Check the connection again later.',
  unavailable: 'Could not load the model list from ChatGPT. Try again.',
  rejected: 'ChatGPT declined access to the model list. Check your plan permissions.',
  invalid: 'ChatGPT returned an unrecognized model list. Try again.',
};
const testErrors = {
  ...limitErrors,
  ...promptAuthErrors,
  reconnect: 'Browser access changed. Check the connection to continue.',
  unavailable: 'Could not reach ChatGPT. Check the connection.',
  rejected: 'ChatGPT declined this request. Check your plan or try a different model.',
  invalid: 'Check the account, model and prompt before sending.',
  busy: 'Another request is in progress. Wait for it to finish.',
};

const incompleteReasons = {
  provider: 'ChatGPT stopped before completing the response.',
  relay: 'ChatGPT replied, but TrogonAI could not safely forward the response.',
  format: 'The Console could not read the response from ChatGPT.',
  'media-type': 'ChatGPT returned an unexpected content type.',
  'missing-type': 'The response had no content type and the Console could not identify its format.',
  'unsupported-type': 'ChatGPT returned an unsupported content type.',
  json: 'The response contained invalid JSON.',
  event: 'ChatGPT sent an unrecognized stream event format.',
  output: 'ChatGPT returned unexpected response fields.',
  'too-large': 'The response exceeded the Console’s size limit.',
  encoding: 'The response contained invalid UTF-8.',
  truncated: 'The stream ended before ChatGPT confirmed completion.',
  'no-text': 'ChatGPT finished without a text answer.',
  timeout: 'The request timed out while waiting for ChatGPT.',
  mismatch: 'The response appears to belong to a different request.',
};

function testFailure(answer: Extract<PlanAnswer, { error: string }>) {
  if (answer.error !== 'incomplete') return testErrors[answer.error];
  const message = answer.reason ? incompleteReasons[answer.reason] : 'The response did not finish.';
  return message + ' The request may count toward your plan.';
}

export function ChatGPTConnection() {
  const [slot, setSlot] = useState<ChatGPTSlot>(() =>
    window.location.search === '?chatgpt=returned&slot=work' ? 'work' : 'personal',
  );
  const [operation, setOperation] = useState<Operation>();
  const busy = !!operation;
  return (
    <Card>
      <CardHeader className="flex-wrap">
        <div className="flex items-center gap-2">
          <ProviderAvatar providerId="openai" />
          <CardTitle>ChatGPT plan</CardTitle>
        </div>
        <Segmented label="ChatGPT account" value={slot} options={slots} onChange={setSlot} disabled={busy} />
      </CardHeader>
      <CardContent className="flex flex-col gap-3 text-sm">
        <PlanAccount key={slot} slot={slot} operation={operation} setOperation={setOperation} />
      </CardContent>
      <CardFooter>
        Personal and Work have separate registrations. Disconnecting stops services from using this connection and keeps
        the registration.
      </CardFooter>
    </Card>
  );
}

type Available = Extract<PlanStatus, { state: 'available' }>;
type Pending = Extract<PlanStatus, { state: 'pending' }>;

type Operation = 'checking' | 'sending' | 'clearing';

function PlanAccount({
  slot,
  operation,
  setOperation,
}: {
  slot: ChatGPTSlot;
  operation: Operation | undefined;
  setOperation: (value: Operation | undefined) => void;
}) {
  const busy = !!operation;
  const [verifiedAt, setVerifiedAt] = useState<string>();
  // Keep the submitted fields mounted while the browser opens the new tab.
  const [account, setAccount] = useState<PlanStatus | (Pending & Pick<Available, 'intent'>)>();
  const intent = account && 'intent' in account ? account.intent : undefined;
  const requiresReconnection = account?.state === 'active' && account.requiresReconnection;
  const [error, setError] = useState<string>();
  const [model, setModel] = useState('');
  const [prompt, setPrompt] = useState(defaultPrompt);
  const [answer, setAnswer] = useState<PlanAnswer | { stopped: true }>();
  const [preview, setPreview] = useState('');
  const request = useRef<AbortController | null>(null);

  const loadStatus = useCallback(
    (submitted?: Available) => {
      request.current?.abort();
      const controller = new AbortController();
      request.current = controller;
      const { signal } = controller;
      // Allow a final status check after the server's ten-minute callback deadline.
      const deadline = Date.now() + 615_000;
      let timer: ReturnType<typeof setTimeout>;
      signal.addEventListener('abort', () => clearTimeout(timer), { once: true });
      setError(undefined);
      setVerifiedAt(undefined);
      setAnswer(undefined);
      setPrompt(defaultPrompt);
      setModel('');
      setAccount(submitted && { state: 'pending', deployment: submitted.deployment, intent: submitted.intent });
      async function poll() {
        try {
          const next = await readPlan(slot, signal);
          if (signal.aborted) return;
          setAccount(next);
          if (next.state === 'active' && !next.requiresReconnection) setModel(next.models[0] ?? '');
          if (next.state === 'pending') {
            if (Date.now() >= deadline) setError('Automatic checks stopped. Check the connection to resume.');
            else timer = setTimeout(poll, 3000);
          }
        } catch {
          if (!signal.aborted) setError('Could not check the ChatGPT connection. Try again.');
        }
      }
      if (submitted) timer = setTimeout(poll, 3000);
      else void poll();
    },
    [slot],
  );

  useEffect(() => {
    loadStatus();
    return () => request.current?.abort();
  }, [loadStatus]);

  const browserAccessChanged = useCallback(() => {
    request.current?.abort();
    setOperation(undefined);
    setPreview('');
    setAccount(undefined);
    setAnswer(undefined);
    setVerifiedAt(undefined);
    setPrompt(defaultPrompt);
    setModel('');
    setError(testErrors.reconnect);
  }, [setOperation]);

  async function clear() {
    if (busy || (account?.state !== 'active' && account?.state !== 'pending')) return;
    request.current?.abort();
    const controller = new AbortController();
    request.current = controller;
    setOperation('clearing');
    setVerifiedAt(undefined);
    setError(undefined);
    setAccount(undefined);
    try {
      const outcome = await clearPlan(slot, account, controller.signal);
      if (outcome === 'removing') {
        if (!controller.signal.aborted) setError('The change is still finishing. Check the ChatGPT connection soon.');
        return;
      }
    } catch {
      if (!controller.signal.aborted) setError('Could not confirm the change. Check the ChatGPT connection.');
      return;
    } finally {
      if (!controller.signal.aborted) setOperation(undefined);
    }
    if (!controller.signal.aborted) loadStatus();
  }

  async function checkConnection() {
    if (busy || requiresReconnection) return;
    if (account?.state !== 'active') return loadStatus();
    const controller = new AbortController();
    request.current = controller;
    setOperation('checking');
    setError(undefined);
    setVerifiedAt(undefined);
    try {
      const next = await refreshPlanModels(slot, account.connectionId, controller.signal);
      if (controller.signal.aborted) return;
      if (next.state === 'changed') {
        setOperation(undefined);
        return loadStatus();
      }
      if (next.state === 'busy') return setError(testErrors.busy);
      setAccount(next);
      if (next.state !== 'active' || next.requiresReconnection) {
        setAnswer(undefined);
        setPrompt(defaultPrompt);
        setModel('');
        return;
      }
      if (!model) setModel(next.models[0] ?? '');
      if (!next.models.includes(model) || (answer && !('text' in answer))) setAnswer(undefined);
      if (!next.modelError) setVerifiedAt(new Date().toLocaleTimeString());
    } catch {
      if (!controller.signal.aborted) setError('Could not refresh the model list. Try checking the connection again.');
    } finally {
      if (!controller.signal.aborted) setOperation(undefined);
    }
  }

  const selected = account?.state === 'active' && !requiresReconnection && account.models.includes(model) ? model : '';
  const valid = !!selected && !!prompt.trim() && prompt.length <= 2000;

  function stop() {
    request.current?.abort();
    setPreview('');
    setAnswer({ stopped: true });
    setOperation(undefined);
  }

  async function send() {
    if (busy || !valid || account?.state !== 'active') return;
    const controller = new AbortController();
    request.current = controller;
    setOperation('sending');
    setVerifiedAt(undefined);
    setError(undefined);
    setAnswer(undefined);
    try {
      const reply = await testPlan(
        { slot, connectionId: account.connectionId, model: selected, prompt },
        controller.signal,
        (text) => {
          if (!controller.signal.aborted) setPreview((previous) => previous + text);
        },
      );
      if (controller.signal.aborted) return;
      const traces = reply.trace ? [reply.trace, ...account.traces].slice(0, 10) : account.traces;
      if ('error' in reply && reply.error === 'reconnect' && reply.trace?.httpStatus === 401) {
        setAccount({
          state: 'available',
          deployment: account.deployment,
          intent: 'reconnect',
          error: 'expired',
          traces,
        });
        setPrompt(defaultPrompt);
        setModel('');
        return;
      }
      if ('error' in reply && reply.error === 'reconnect') {
        browserAccessChanged();
        return;
      }
      setAnswer(reply);
      if (reply.trace) setAccount({ ...account, traces });
    } catch {
      if (!controller.signal.aborted) setAnswer({ error: 'incomplete' });
    } finally {
      if (!controller.signal.aborted) {
        setPreview('');
        setOperation(undefined);
      }
    }
  }

  return (
    <>
      {account && (
        <dl className="flex flex-wrap gap-x-8 gap-y-2">
          <div className="min-w-0">
            <dt className="text-muted-foreground text-xs">Application</dt>
            <dd className="font-medium wrap-anywhere" dir="auto">
              {account.deployment.displayName}
            </dd>
          </div>
          <div className="min-w-0">
            <dt className="text-muted-foreground text-xs">Organization</dt>
            <dd className="font-mono wrap-anywhere">{account.deployment.organization}</dd>
          </div>
          <div className="min-w-0">
            <dt className="text-muted-foreground text-xs">Environment</dt>
            <dd className="font-medium wrap-anywhere">{account.deployment.environment}</dd>
          </div>
        </dl>
      )}
      {!account && !error && <p role="status">Checking your ChatGPT account…</p>}
      {error && (
        <p role="alert" className="text-danger-ink">
          {error}
        </p>
      )}
      {account?.state === 'locked' && (
        <section className="bg-muted flex min-w-0 flex-col gap-2 rounded-lg border p-3">
          <h3 className="flex items-center gap-2 font-medium">
            <LockKeyholeIcon aria-hidden="true" className="size-4" />
            Approve this browser to manage ChatGPT
          </h3>
          <p>
            Authorized services can still use your saved connection. Approval gives this browser access for up to eight
            hours without another ChatGPT sign-in.
          </p>
          <p>Only approve your own browser. Run this command from the repository root on this computer.</p>
          <code className="bg-card rounded border p-2 text-xs wrap-anywhere select-all">
            {`mise run provider-demo:unlock ${slot} ${account.requestId}`}
          </code>
          <p>
            Then click <strong>Check connection</strong>. If the request expires after five minutes, use the same button
            to get a new command.
          </p>
        </section>
      )}
      {account?.state === 'available' && (
        <>
          {account.error ? (
            <p role="alert" className="text-danger-ink">
              {signInErrors[account.error]}
            </p>
          ) : (
            !intent && (
              <p role="alert" className="text-danger-ink">
                Could not confirm the registration. Check the connection.
              </p>
            )
          )}
          {intent === 'register' && (
            <p>
              This will create a new ChatGPT registration for {slot === 'personal' ? 'Personal' : 'Work'} in this
              deployment. Choose the workspace you want to use when ChatGPT opens.
            </p>
          )}
          {intent === 'reconnect' && (
            <p>
              Reuse the saved registration. Sign in with the same account and select the original ChatGPT workspace.
            </p>
          )}
        </>
      )}
      {account?.state === 'pending' && !error && (
        <p role="status">Finish signing in with ChatGPT in the other tab. This page will update automatically.</p>
      )}
      {requiresReconnection && (
        <p role="alert" className="text-danger-ink">
          This connection can only be removed. It was saved before TrogonAI recorded service permissions, or an earlier
          disconnect did not finish. Disconnect ChatGPT, then reconnect using the saved registration to grant access.
        </p>
      )}
      {account?.state === 'active' && !requiresReconnection && (
        <>
          <p role="status">
            Connected
            {account.email && (
              <>
                {' '}
                as <bdi className="break-all">{account.email}</bdi>
              </>
            )}
            .
          </p>
          {account.models.length === 0 ? (
            !error &&
            operation !== 'checking' &&
            (account.modelError ? (
              <p role="alert" className="text-danger-ink">
                {modelErrors[account.modelError]}
              </p>
            ) : (
              !verifiedAt && <p>No models are available for this account.</p>
            ))
          ) : (
            <form
              className="flex flex-col gap-2"
              onSubmit={(event) => {
                event.preventDefault();
                void send();
              }}
            >
              <Label htmlFor="chatgpt-model">Model</Label>
              <select
                id="chatgpt-model"
                className="border-input bg-card focus-visible:ring-ring h-9 min-w-0 rounded-lg border px-2 font-mono text-sm focus-visible:ring-2"
                disabled={busy}
                value={selected}
                onChange={(event) => {
                  setModel(event.currentTarget.value);
                  setAnswer(undefined);
                }}
              >
                {!selected && (
                  <option value="" disabled>
                    Model unavailable. Choose another model.
                  </option>
                )}
                {account.models.map((item) => (
                  <option key={item} value={item}>
                    {item}
                  </option>
                ))}
              </select>
              <Label htmlFor="chatgpt-prompt">Test prompt</Label>
              <Textarea
                id="chatgpt-prompt"
                required
                rows={3}
                maxLength={2000}
                autoComplete="off"
                spellCheck={false}
                disabled={busy}
                value={prompt}
                onChange={(event) => {
                  setPrompt(event.currentTarget.value);
                  setAnswer(undefined);
                }}
              />
              <p id="chatgpt-usage" className="text-muted-foreground text-xs">
                Each test sends one request using this ChatGPT plan. It counts toward your usage limits.
              </p>
              <div className="flex flex-wrap items-center gap-2">
                <Button type="submit" aria-describedby="chatgpt-usage" disabled={busy || !valid}>
                  <SendIcon aria-hidden="true" />
                  {operation === 'sending'
                    ? preview
                      ? 'Receiving response…'
                      : 'Waiting for ChatGPT…'
                    : 'Send test prompt'}
                </Button>
                {operation === 'sending' && (
                  <Button type="button" variant="outline" onClick={stop}>
                    <SquareIcon aria-hidden="true" />
                    Stop
                  </Button>
                )}
              </div>
            </form>
          )}
          {preview && (
            <section
              aria-label="Streaming ChatGPT response"
              aria-busy="true"
              className="bg-muted flex flex-col gap-2 rounded-lg border p-3"
            >
              <h3 className="font-medium">Streaming response</h3>
              <p dir="auto" className="max-h-80 overflow-auto break-words whitespace-pre-wrap">
                {preview}
              </p>
            </section>
          )}
          {answer &&
            ('stopped' in answer ? (
              <p role="status">Response stopped. The request may count toward your plan.</p>
            ) : 'error' in answer ? (
              <p role="alert" className="text-danger-ink">
                {testFailure(answer)}
              </p>
            ) : (
              <section
                aria-label="ChatGPT response"
                aria-live="polite"
                className="bg-muted flex flex-col gap-2 rounded-lg border p-3"
              >
                <h3 className="font-medium">
                  {answer.modelSource === 'requested' ? 'Requested model' : 'Response from'}{' '}
                  <bdi className="font-mono break-all">{answer.model}</bdi>
                </h3>
                <p dir="auto" className="max-h-80 overflow-auto break-words whitespace-pre-wrap">
                  {answer.text ?? 'Request completed without text output.'}
                </p>
              </section>
            ))}
        </>
      )}
      {account?.state === 'active' && !requiresReconnection && verifiedAt && (
        <p role="status">
          Connection verified with ChatGPT.{' '}
          {account.models.length === 0
            ? 'No models available'
            : `${account.models.length} ${account.models.length === 1 ? 'model' : 'models'} available`}
          . Checked at {verifiedAt}.
        </p>
      )}
      <div className="flex flex-wrap items-center gap-2">
        {account && intent && (
          <form
            action="/auth/chatgpt/connect"
            method="post"
            target="_blank"
            rel="noopener"
            hidden={account.state !== 'available'}
            onSubmit={(event) => {
              if (account.state !== 'available' || !account.intent) event.preventDefault();
              else loadStatus(account);
            }}
          >
            <input type="hidden" name="slot" value={slot} />
            <input type="hidden" name="deployment" value={deploymentKey(account.deployment)} />
            <input type="hidden" name="intent" value={intent} />
            <Button type="submit">
              {intent === 'register' ? 'Create ChatGPT registration' : 'Reconnect ChatGPT'}
              <ExternalLinkIcon aria-hidden="true" />
            </Button>
          </form>
        )}
        {!requiresReconnection &&
          (error ||
            account?.state === 'active' ||
            account?.state === 'locked' ||
            (account?.state === 'available' && !intent)) && (
            <Button type="button" variant="outline" disabled={busy} onClick={checkConnection}>
              {operation === 'checking' ? 'Checking connection…' : 'Check connection'}
            </Button>
          )}
        {(account?.state === 'pending' || account?.state === 'active') && (
          <Button
            type="button"
            className="self-start"
            variant={account.state === 'active' ? 'destructive' : 'outline'}
            disabled={busy}
            onClick={clear}
          >
            {account.state === 'active' ? 'Disconnect ChatGPT' : 'Cancel ChatGPT sign-in'}
          </Button>
        )}
      </div>
      {!requiresReconnection && account && 'traces' in account && (
        <RequestTraces traces={account.traces} reasons={incompleteReasons} />
      )}
      {account?.state === 'active' && (
        <EventLedger
          provider="chatgpt"
          slot={slot}
          connectionId={account.connectionId}
          busy={busy}
          onAccessChanged={browserAccessChanged}
        />
      )}
    </>
  );
}
