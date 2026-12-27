import { ArrowLeftIcon, ArrowRightIcon, LockKeyholeIcon } from 'lucide-react';
import { useState } from 'react';

import { ConsoleSignOut } from '@/components/console-session';
import { useDashboardCapabilities } from '@/components/dashboard-capabilities';
import { PageHeader } from '@/components/page-header';
import { ThemeProvider } from '@/components/theme-provider';
import { buttonVariants } from '@/components/ui/button';
import { Card, CardContent, CardHeader, CardTitle } from '@/components/ui/card';
import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';

import { consoleOrigin, settingsLink } from './settings-destination';

export default function AccountLauncher() {
  const features = useDashboardCapabilities();
  const configured = consoleOrigin(import.meta.env.VITE_PROVIDER_CONSOLE_ORIGIN ?? '');
  const [address, setAddress] = useState(configured ?? '');
  const origin = consoleOrigin(address.trim());

  return (
    <ThemeProvider>
      <main className="mx-auto flex max-w-2xl flex-col items-start gap-6 px-4 py-8 sm:px-6 sm:py-12">
        <div className="flex w-full items-center justify-between">
          {features.has('gateway') && (
            <a className={buttonVariants({ variant: 'outline' })} href="/gateway">
              <ArrowLeftIcon aria-hidden="true" /> Dashboard
            </a>
          )}
          <ConsoleSignOut />
        </div>
        <PageHeader
          eyebrow="Provider settings"
          title="Connect a provider account"
          description="Open Provider Settings, choose your provider and approve access on the provider’s site."
        />
        <Card className="w-full">
          <CardHeader>
            <CardTitle>Provider settings</CardTitle>
            <LockKeyholeIcon className="size-4" aria-hidden="true" />
          </CardHeader>
          <CardContent className="flex flex-col gap-3">
            {!configured && (
              <p role="status" className="text-sm">
                Open{' '}
                <a className="underline" href="/provider-settings?view=personal">
                  local Provider Settings
                </a>{' '}
                to manage connections on this Console.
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
        </Card>
      </main>
    </ThemeProvider>
  );
}
