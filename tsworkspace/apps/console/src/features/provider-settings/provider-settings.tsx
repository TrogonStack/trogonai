import { BirdIcon, CheckIcon, CopyIcon, KeyRoundIcon, LockKeyholeIcon, LogOutIcon, SearchIcon } from 'lucide-react';
import { useState } from 'react';

import { PageHeader } from '@/components/page-header';
import { ProviderAvatar } from '@/components/provider-avatar';
import { ThemeProvider } from '@/components/theme-provider';
import { Button } from '@/components/ui/button';
import { Card, CardContent, CardFooter, CardHeader, CardTitle } from '@/components/ui/card';
import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';
import { Textarea } from '@/components/ui/textarea';
import type { SecretRefId } from '@/features/secrets/domain/secret-ref';

import { openAI } from './directory';
import { useDirectory } from './use-directory';

function ReferenceRow({ reference }: { reference: SecretRefId }) {
  const [copy, setCopy] = useState<'idle' | 'copied' | 'failed'>('idle');
  const copyReference = async () => {
    try {
      await navigator.clipboard.writeText(reference);
      setCopy('copied');
    } catch {
      setCopy('failed');
    }
  };
  return (
    <li className="flex flex-col gap-2 p-4">
      <div className="flex flex-wrap items-center gap-3">
        <KeyRoundIcon aria-hidden="true" className="text-muted-foreground size-4" />
        <code className="min-w-0 flex-1 text-[13px] break-all select-all">{reference}</code>
        <Button type="button" variant="outline" size="sm" onClick={copyReference}>
          {copy === 'copied' ? <CheckIcon /> : <CopyIcon />}
          {copy === 'copied' ? 'Copied' : 'Copy reference'}
        </Button>
      </div>
      {copy === 'failed' ? (
        <p role="alert" className="text-danger-ink text-sm">
          Select the reference and copy it manually.
        </p>
      ) : null}
    </li>
  );
}

export default function ProviderSettings() {
  const {
    state,
    project,
    invalidProject,
    reference,
    invalidReference,
    signedOut,
    canLookup,
    canEnroll,
    clear,
    lookup,
    editReference,
    enroll,
    logout,
  } = useDirectory();
  const signingOut = state.kind === 'signing-out';
  const enrolling = state.kind === 'enrolling';
  return (
    <ThemeProvider>
      <div className="border-sidebar-border bg-sidebar/95 border-b">
        <div className="mx-auto flex min-h-14 max-w-4xl items-center gap-2.5 px-4 sm:px-6">
          <span className="keycap-primary flex size-8 items-center justify-center rounded-md">
            <BirdIcon className="size-4" aria-hidden="true" />
          </span>
          <div className="flex flex-1 flex-col gap-0.5 leading-none">
            <span className="text-sm font-semibold tracking-tight">TrogonAi</span>
            <span className="micro text-muted-foreground text-[9.5px]">Console</span>
          </div>
          {!signingOut ? (
            <form action="/auth/login" method="post" onSubmit={() => clear()}>
              <Button type="submit" variant="outline">
                {state.kind === 'loaded' || state.kind === 'enrolled' ? 'Switch account' : 'Sign in'}
              </Button>
            </form>
          ) : null}
          {!signedOut ? (
            <Button type="button" variant="ghost" disabled={signingOut} onClick={logout}>
              <LogOutIcon /> {signingOut ? 'Signing out…' : 'Sign out'}
            </Button>
          ) : null}
        </div>
      </div>
      <main className="mx-auto flex max-w-4xl flex-col gap-6 px-4 py-8 sm:px-6 sm:py-12">
        <PageHeader
          eyebrow="Model access"
          title="Provider settings"
          description="Find OpenAI credentials for a project or enroll an approved reference for your provider connection."
        />
        <Card>
          <CardHeader className="justify-start">
            <ProviderAvatar providerId={openAI.providerId} />
            <div className="flex min-w-0 flex-col gap-0.5">
              <h2 className="text-sm font-semibold">OpenAI Responses</h2>
              <code className="text-muted-foreground text-xs break-all">{openAI.baseUrl}</code>
            </div>
          </CardHeader>
          <CardContent>
            <form
              className="flex flex-col gap-2"
              onSubmit={(event) => {
                event.preventDefault();
                void lookup();
              }}
            >
              <Label htmlFor="provider-project">Project ID</Label>
              <div className="flex flex-col gap-2 sm:flex-row">
                <Input
                  id="provider-project"
                  required
                  autoComplete="off"
                  spellCheck={false}
                  autoCapitalize="none"
                  placeholder="Enter your project ID"
                  aria-invalid={invalidProject}
                  value={project}
                  disabled={signingOut}
                  onChange={(event) => clear(event.currentTarget.value)}
                />
                <Button type="submit" disabled={!canLookup}>
                  <SearchIcon /> {state.kind === 'loading' ? 'Searching…' : 'Find credentials'}
                </Button>
              </div>
              {invalidProject ? (
                <p role="alert" className="text-danger-ink text-sm">
                  Project IDs must fit within 256 bytes.
                </p>
              ) : null}
            </form>
          </CardContent>
          <CardFooter className="text-muted-foreground text-xs">
            <LockKeyholeIcon className="size-3.5 shrink-0" aria-hidden="true" />
            Only references are shown. API keys stay in custody.
          </CardFooter>
        </Card>
        <section aria-live="polite" aria-busy={state.kind === 'loading'}>
          {state.kind === 'failed' ? (
            <p role="alert" className="text-danger-ink text-sm">
              {state.message}
            </p>
          ) : null}
          {signedOut ? (
            <p role="status" className="text-sm">
              {state.kind === 'signed-out' ? 'Signed out. ' : null}Sign in to view or enroll project credentials.
            </p>
          ) : null}
          {state.kind === 'loaded' ? (
            <Card>
              <CardHeader>
                <CardTitle>Eligible credentials</CardTitle>
                <span className="text-muted-foreground font-mono text-xs">{state.references.length}</span>
              </CardHeader>
              {state.references.length ? (
                <ul className="divide-border divide-y">
                  {state.references.map((reference) => (
                    <ReferenceRow reference={reference} key={reference} />
                  ))}
                </ul>
              ) : (
                <CardContent className="text-muted-foreground text-sm">
                  No OpenAI credentials are available for this project. Check the project ID or enroll an approved
                  reference below.
                </CardContent>
              )}
            </Card>
          ) : null}
        </section>
        {!signedOut && !signingOut ? (
          <Card>
            <CardHeader>
              <CardTitle>Enroll an OpenAI credential</CardTitle>
            </CardHeader>
            <CardContent>
              <form
                className="flex flex-col gap-2"
                aria-busy={enrolling}
                onSubmit={(event) => {
                  event.preventDefault();
                  void enroll();
                }}
              >
                <p id="enrollment-help" className="text-muted-foreground text-sm">
                  An operator must first place the key in custody. Use the reference from the approved enrollment plan
                  for the project above. Never paste an API key.
                </p>
                <Label htmlFor="approved-reference">Approved custody reference</Label>
                <div className="flex flex-col gap-2 sm:flex-row">
                  <Textarea
                    id="approved-reference"
                    rows={1}
                    className="min-h-8 flex-1 resize-none py-1 font-mono"
                    placeholder="43-character reference"
                    autoComplete="off"
                    spellCheck={false}
                    autoCapitalize="none"
                    required
                    aria-invalid={invalidReference}
                    aria-describedby={invalidReference ? 'enrollment-help reference-error' : 'enrollment-help'}
                    value={reference}
                    disabled={enrolling || !project.trim()}
                    onChange={(event) => editReference(event.currentTarget.value)}
                  />
                  <Button type="submit" disabled={!canEnroll}>
                    <KeyRoundIcon /> {enrolling ? 'Enrolling…' : 'Enroll credential'}
                  </Button>
                </div>
                {invalidReference ? (
                  <p id="reference-error" role="alert" className="text-danger-ink text-sm">
                    Use exactly 43 letters, digits, underscores or hyphens, with no spaces or line breaks.
                  </p>
                ) : null}
                {state.kind === 'enrollment-failed' ? (
                  <p role="alert" className="text-danger-ink text-sm">
                    {state.message}
                  </p>
                ) : null}
                {state.kind === 'enrolled' ? (
                  <p role="status" className="text-sm">
                    Enrollment confirmed. Select Find credentials to refresh this project.
                  </p>
                ) : null}
              </form>
            </CardContent>
          </Card>
        ) : null}
      </main>
    </ThemeProvider>
  );
}
