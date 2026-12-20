import { Code, ConnectError } from '@connectrpc/connect';
import { ExternalLinkIcon, LoaderCircleIcon } from 'lucide-react';
import { useEffect, useEffectEvent, useRef, useState, type RefObject } from 'react';

import { Button } from '@/components/ui/button';
import { Dialog, DialogTrigger } from '@/components/ui/dialog';
import { Label } from '@/components/ui/label';

import { BrowserSignIn } from './browser-sign-in';
import { sessionRequest } from './directory';
import { defaultSlot, readPersonalAccount, type PersonalAccount } from './personal-account';

type ConsentProps = {
  account: PersonalAccount;
  sessionTag?: string;
  awaitingConsent?: RefObject<boolean>;
  cancel?: () => void;
  submit: (value: string) => void;
  onUpdate: (account: PersonalAccount) => void;
  requireSignIn?: () => void;
};

function SignIn({
  account,
  sessionTag,
  onStart,
  started,
}: Pick<ConsentProps, 'account' | 'sessionTag'> & { onStart: () => void; started: boolean }) {
  const reconnect = account.state === 'reconnect';
  return (
    <form
      action={reconnect ? '/auth/provider/reconnect' : '/auth/provider/connect'}
      method="post"
      target="_blank"
      rel="noopener"
      hidden={started}
      onSubmit={(event) => {
        if (started) event.preventDefault();
        else onStart();
      }}
    >
      {sessionTag ? <input type="hidden" name="sessionTag" value={sessionTag} /> : null}
      {account.slot !== defaultSlot ? <input type="hidden" name="slot" value={account.slot} /> : null}
      {reconnect ? (
        <>
          <input type="hidden" name="connectionId" value={account.connectionId} />
          <input type="hidden" name="revision" value={account.revision.toString()} />
        </>
      ) : null}
      <Button type="submit" className="rounded-full px-4">
        Open link <ExternalLinkIcon aria-hidden="true" />
      </Button>
    </form>
  );
}

function ManualCallback({ submit }: Pick<ConsentProps, 'submit'>) {
  const field = useRef<HTMLInputElement>(null);
  return (
    <form
      className="flex min-w-0 flex-col gap-2"
      autoComplete="off"
      method="post"
      onSubmit={(event) => {
        event.preventDefault();
        if (!field.current) return;
        const value = field.current.value;
        field.current.value = '';
        submit(value);
      }}
    >
      <div className="flex items-center gap-2">
        <Label htmlFor="provider-callback">Callback URL</Label>
        <span className="text-muted-foreground rounded-full border px-2 font-mono text-xs">Optional</span>
      </div>
      <p id="callback-help" className="text-muted-foreground text-xs leading-5">
        If the redirect cannot finish in the other browser, paste your full return URL here. Never share it.
      </p>
      <div className="flex flex-col gap-2 sm:flex-row">
        <input
          className="border-input bg-card focus-visible:ring-ring h-9 min-w-0 flex-1 rounded-lg border px-3 font-mono text-xs focus-visible:ring-2"
          ref={field}
          id="provider-callback"
          type="password"
          placeholder={window.location.origin + '/auth/provider/callback'}
          autoComplete="off"
          autoCapitalize="none"
          spellCheck={false}
          aria-describedby="callback-help"
          required
        />
        <Button type="submit" variant="outline" className="h-9 rounded-full">
          Submit callback URL
        </Button>
      </div>
    </form>
  );
}

export function PersonalConsent({
  account,
  sessionTag,
  submit,
  cancel,
  awaitingConsent,
  onUpdate,
  requireSignIn,
}: ConsentProps) {
  const local = !!cancel;
  const [open, setOpen] = useState(false);
  const [phase, setPhase] = useState<'ready' | 'waiting' | 'stopped'>(
    account.state === 'pending' ? 'waiting' : 'ready',
  );
  const waiting = phase === 'waiting';
  const stopped = phase === 'stopped';
  const provider = account.accounts?.find((entry) => entry.slot === account.slot)?.provider ?? account.label;
  const update = useEffectEvent(onUpdate);
  const signIn = useEffectEvent(() => requireSignIn?.());

  useEffect(() => {
    if (!waiting) return;
    if (awaitingConsent) awaitingConsent.current = true;
    const request = new AbortController();
    const deadline = Date.now() + 10 * 60_000;
    let timer: ReturnType<typeof setTimeout>;
    async function poll() {
      if (Date.now() >= deadline) {
        setPhase('stopped');
        return;
      }
      try {
        const latest = await readPersonalAccount(account.slot, sessionRequest(request.signal, sessionTag), local);
        if (request.signal.aborted) return;
        const currentProvider =
          latest?.accounts?.find((entry) => entry.slot === account.slot)?.provider ?? latest?.label;
        if (
          !latest ||
          latest.project !== account.project ||
          latest.label !== account.label ||
          currentProvider !== provider ||
          (account.state === 'reconnect' && latest.state === 'active' && account.connectionId !== latest.connectionId)
        ) {
          setPhase('stopped');
          return;
        }
        if (local && latest.state === 'available') {
          setOpen(false);
          setPhase('ready');
          update(latest);
          return;
        }
        if (latest.state === 'active') {
          update(latest);
          return;
        }
      } catch (error) {
        if (request.signal.aborted) return;
        if (!local && ConnectError.from(error).code === Code.Unauthenticated) {
          signIn();
          return;
        }
        setPhase('stopped');
        return;
      }
      timer = setTimeout(poll, 3000);
    }
    timer = setTimeout(poll, 3000);
    return () => {
      if (awaitingConsent) awaitingConsent.current = false;
      clearTimeout(timer);
      request.abort();
    };
  }, [account, awaitingConsent, local, provider, sessionTag, waiting]);

  const cancelButton = cancel && (waiting || stopped) && (
    <Button type="button" className="self-start" variant="outline" onClick={cancel}>
      Cancel sign-in
    </Button>
  );

  return (
    <Dialog open={open} onOpenChange={setOpen}>
      {stopped && <p role="status">Automatic checks stopped. Select Check again to refresh your account.</p>}
      <DialogTrigger render={<Button type="button" className="self-start" />}>
        {waiting || stopped
          ? 'Finish sign-in'
          : account.state === 'reconnect'
            ? 'Reconnect with OAuth'
            : 'Connect with OAuth'}
      </DialogTrigger>
      {!open && cancelButton}
      <BrowserSignIn
        provider={provider}
        callback={<ManualCallback submit={submit} />}
        status={
          <>
            <p role="status" className="flex items-center gap-2 font-mono">
              {waiting && <LoaderCircleIcon className="size-4 motion-safe:animate-spin" aria-hidden="true" />}
              {waiting
                ? 'Waiting for authentication…'
                : stopped
                  ? 'Close and select Check again to refresh status.'
                  : 'Ready to sign in'}
            </p>
            {waiting && <span className="text-muted-foreground">Closing this dialog won’t stop sign-in.</span>}
            {open && cancelButton}
          </>
        }
      >
        <p className="font-medium">Open the sign-in page and authorize access</p>
        {local && (
          <p className="text-muted-foreground text-sm">
            OpenRouter will create an API key. You can edit the suggested $0.01 limit and one-hour expiry before
            approving.
          </p>
        )}
        {account.authorizationOrigin && (
          <code className="bg-muted rounded-lg border px-3 py-2 text-xs break-all">{account.authorizationOrigin}</code>
        )}
        {(waiting || stopped) && (
          <p className="text-muted-foreground text-xs">Finish authorizing in the provider tab.</p>
        )}
        {account.state !== 'pending' && (
          <SignIn
            account={account}
            sessionTag={sessionTag}
            started={waiting || stopped}
            onStart={() => setPhase('waiting')}
          />
        )}
      </BrowserSignIn>
    </Dialog>
  );
}
