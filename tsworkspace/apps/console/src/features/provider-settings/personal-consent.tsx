import { useRef } from 'react';

import { Button } from '@/components/ui/button';
import { Label } from '@/components/ui/label';

import { defaultSlot, type PersonalAccount } from './personal-account';

function SignIn({ account, remote = false }: { account: PersonalAccount; remote?: boolean }) {
  const reconnect = account.state === 'reconnect';
  return (
    <form
      action={reconnect ? '/auth/provider/reconnect' : '/auth/provider/connect'}
      method="post"
      target={remote ? '_blank' : undefined}
      rel={remote ? 'noopener' : undefined}
    >
      {account.slot !== defaultSlot ? <input type="hidden" name="slot" value={account.slot} /> : null}
      {reconnect ? (
        <>
          <input type="hidden" name="connectionId" value={account.connectionId} />
          <input type="hidden" name="revision" value={account.revision.toString()} />
        </>
      ) : null}
      <Button type="submit" variant={remote ? 'outline' : 'default'}>
        {remote ? 'Open sign-in in a new tab' : reconnect ? 'Reconnect with OAuth' : 'Connect with OAuth'}
      </Button>
    </form>
  );
}

export function PersonalConsent({ account, submit }: { account: PersonalAccount; submit: (value: string) => void }) {
  const field = useRef<HTMLInputElement>(null);
  const pending = account.state === 'pending';
  return (
    <>
      {pending ? null : <SignIn account={account} />}
      <details className="border-border rounded-lg border p-3">
        <summary className="cursor-pointer font-medium">Finish sign-in from another browser</summary>
        <div className="flex flex-col gap-3 pt-3">
          <p className="text-muted-foreground">
            Start one sign-in at a time. Keep this tab open. When you return, reopen your personal account if prompted.
            If sign-in finished in the new tab, select <strong>Check again</strong>.
          </p>
          {pending ? null : <SignIn account={account} remote />}
          <form
            className="flex flex-col gap-2"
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
            <Label htmlFor="provider-callback">Callback URL</Label>
            <p id="callback-help" className="text-muted-foreground">
              If your other browser cannot finish the redirect, paste the full return URL from your own sign-in here.
              Never share this URL.
            </p>
            <input
              className="border-input bg-card focus-visible:ring-ring h-9 min-w-0 rounded-lg border px-2 focus-visible:ring-2"
              ref={field}
              id="provider-callback"
              type="password"
              autoComplete="off"
              autoCapitalize="none"
              spellCheck={false}
              aria-describedby="callback-help"
              required
            />
            <Button type="submit" variant="outline" className="self-start">
              Submit callback URL
            </Button>
          </form>
        </div>
      </details>
    </>
  );
}
