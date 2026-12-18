import { ArrowLeftIcon, ArrowRightIcon, LockKeyholeIcon } from 'lucide-react';
import { useState } from 'react';

import { PageHeader } from '@/components/page-header';
import { ThemeProvider } from '@/components/theme-provider';
import { Button, buttonVariants } from '@/components/ui/button';
import { Card, CardContent, CardFooter, CardHeader, CardTitle } from '@/components/ui/card';
import { Dialog, DialogClose } from '@/components/ui/dialog';
import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';
import { BrowserSignIn } from '@/features/provider-settings/browser-sign-in';

import { consoleOrigin, settingsLink } from './settings-destination';

export default function AccountLauncher() {
  const configured = consoleOrigin(import.meta.env.VITE_PROVIDER_CONSOLE_ORIGIN ?? '');
  const [address, setAddress] = useState(configured ?? '');
  const origin = consoleOrigin(address.trim());

  return (
    <ThemeProvider>
      <main className="mx-auto flex max-w-2xl flex-col items-start gap-6 px-4 py-8 sm:px-6 sm:py-12">
        <a className={buttonVariants({ variant: 'outline' })} href="/">
          <ArrowLeftIcon aria-hidden="true" /> Dashboard
        </a>
        <PageHeader
          eyebrow="Provider settings"
          title="Connect a provider account"
          description="Open Provider Settings, choose your provider and approve access on the provider’s site."
        />
        <Card className="w-full">
          <CardHeader>
            <CardTitle>Sign-in service</CardTitle>
            <LockKeyholeIcon className="size-4" aria-hidden="true" />
          </CardHeader>
          <CardContent className="flex flex-col gap-3">
            {!configured && (
              <p role="status" className="text-sm">
                Start the local demo with Docker Compose or use an existing TrogonAI Console.
              </p>
            )}
            <details open={!!configured} className="min-w-0">
              <summary className="cursor-pointer font-medium">
                {configured ? 'Configured Console' : 'Use an existing Console'}
              </summary>
              <div className="flex flex-col gap-2 pt-3">
                <Label htmlFor="console-origin">TrogonAI Console address</Label>
                <Input
                  id="console-origin"
                  type="url"
                  autoComplete="off"
                  spellCheck={false}
                  placeholder="https://console.example.com"
                  value={address}
                  readOnly={!!configured}
                  onChange={(event) => setAddress(event.currentTarget.value)}
                  aria-invalid={!!address && !origin}
                  aria-describedby="address-help"
                />
                <p id="address-help" className="text-muted-foreground">
                  Use the HTTPS address of your own Console. Never enter a provider login URL, callback URL or API key.
                </p>
                {address && !origin ? (
                  <p role="alert" className="text-danger-ink">
                    Enter only the HTTPS origin, without a path, credentials or query.
                  </p>
                ) : null}
                {origin ? (
                  <div className="flex flex-wrap gap-2">
                    <a className={buttonVariants()} href={settingsLink(true, origin)} referrerPolicy="no-referrer">
                      Connect account <ArrowRightIcon aria-hidden="true" />
                    </a>
                    <a
                      className={buttonVariants({ variant: 'outline' })}
                      href={settingsLink(false, origin)}
                      referrerPolicy="no-referrer"
                    >
                      Project credentials
                    </a>
                  </div>
                ) : null}
              </div>
            </details>
          </CardContent>
          {!configured && (
            <CardFooter className="text-muted-foreground text-xs">
              <details>
                <summary className="text-foreground cursor-pointer">Set up local sign-in</summary>
                <ol className="flex list-decimal flex-col gap-2 pt-2 pl-4">
                  <li>
                    From the repository root, run <code>mise run provider-demo:up</code> to start the Console and
                    backend with Docker Compose.
                  </li>
                  <li>
                    Run <code>mise run provider-demo:open</code> to open the saved Chrome profile. If you’re already
                    using it, open{' '}
                    <a
                      className="underline"
                      href="https://localhost:8444/provider-settings?view=personal"
                      referrerPolicy="no-referrer"
                    >
                      local Provider Settings
                    </a>{' '}
                    on the default port.
                  </li>
                  <li>Choose ChatGPT or OpenRouter and approve the connection.</li>
                </ol>
              </details>
            </CardFooter>
          )}
        </Card>
        {!configured && window.location.search === '?view=personal' && (
          <Dialog defaultOpen>
            <BrowserSignIn
              provider="Provider"
              status={
                <p role="status" className="text-warning-ink font-mono">
                  Sign-in service required
                </p>
              }
              callback={
                <div className="flex flex-col gap-1">
                  <p className="font-medium">
                    Callback URL <span className="text-muted-foreground font-mono text-xs">Optional</span>
                  </p>
                  <p className="text-muted-foreground text-xs leading-5">
                    After you start sign-in, you can paste the return URL here if your browser can’t finish the
                    redirect.
                  </p>
                </div>
              }
            >
              <p className="font-medium">Set up browser sign-in</p>
              <p className="text-muted-foreground text-sm">
                The local dashboard has no sign-in service configured. Connect the Console first to see your providers
                and open their sign-in pages.
              </p>
              <DialogClose render={<Button className="self-start rounded-full" />}>View setup</DialogClose>
            </BrowserSignIn>
          </Dialog>
        )}
      </main>
    </ThemeProvider>
  );
}
