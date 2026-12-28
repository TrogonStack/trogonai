import { BirdIcon, CheckIcon, CopyIcon, KeyRoundIcon, LockKeyholeIcon, LogOutIcon, SearchIcon } from 'lucide-react';
import { useEffect, useState } from 'react';

import { ConsoleSignOut, useConsoleSignOut } from '@/components/console-session';
import { useDashboardCapabilities } from '@/components/dashboard-capabilities';
import { PageHeader } from '@/components/page-header';
import { ProviderAvatar } from '@/components/provider-avatar';
import { ThemeProvider } from '@/components/theme-provider';
import { Button, buttonVariants } from '@/components/ui/button';
import { Card, CardContent, CardFooter, CardHeader, CardTitle } from '@/components/ui/card';
import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';
import { Segmented } from '@/components/ui/segmented';
import { Textarea } from '@/components/ui/textarea';
import type { SecretRefId } from '@/features/secrets/domain/secret-ref';

import { ActivationControls } from './activation-controls';
import { useExternalSession, usePublicAuthConfig, type VerifiedSession, type PublicAuthConfig } from './auth-config';
import { BedrockCredentials } from './bedrock-credentials';
import { ChatGPTConnection } from './chatgpt-connection';
import { bedrock, openAI } from './directory';
import { returnedAccountSlot } from './personal-account';
import { PersonalConnection } from './personal-connection';
import { RegistrationControls } from './registration-controls';
import { SessionControls } from './session-controls';
import { useDirectory } from './use-directory';

function ReferenceRow({
  reference,
  selected,
  onSelect,
}: {
  reference: SecretRefId;
  selected: boolean;
  onSelect: (reference: SecretRefId) => void;
}) {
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
        <label className="flex min-w-0 flex-1 cursor-pointer items-center gap-3">
          <input
            type="radio"
            name="eligible-credential"
            autoComplete="off"
            checked={selected}
            onChange={() => onSelect(reference)}
            className="accent-primary size-4 shrink-0"
          />
          <code className="text-[13px] break-all select-all">{reference}</code>
        </label>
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

function RevocationControls({ directory }: { directory: ReturnType<typeof useDirectory> }) {
  const { state, project, connectionId, reviewRevocation, cancelRevocation, revoke } = directory;
  switch (state.kind) {
    case 'checked':
      return state.status.lifecycle === 'Revoked' ? null : (
        <Button type="button" variant="destructive" className="self-start" onClick={reviewRevocation}>
          Revoke connection
        </Button>
      );
    case 'confirming':
      return (
        <div
          role="group"
          aria-label="Confirm revocation"
          className="border-danger/40 flex flex-col gap-3 rounded-lg border p-3"
        >
          <p className="text-sm" id="revocation-warning">
            Revoke <bdi className="font-mono break-all">{connectionId}</bdi> in project{' '}
            <bdi className="font-mono break-all">{project.trim()}</bdi> at revision{' '}
            <span className="font-mono">{state.status.revision.toString()}</span>? This is permanent.
          </p>
          <div className="flex flex-wrap justify-end gap-2">
            <Button type="button" variant="outline" onClick={cancelRevocation}>
              Cancel
            </Button>
            <Button type="button" variant="danger" aria-describedby="revocation-warning" onClick={revoke}>
              Confirm revocation
            </Button>
          </div>
        </div>
      );
    case 'revoking':
      return (
        <p role="status" className="text-sm">
          Revoking connection…
        </p>
      );
    case 'unconfirmed':
      return (
        <>
          <p role="alert" id="revocation-retry" className="text-danger-ink text-sm">
            Revocation could not be confirmed. Check the connection again or retry the same permanent revocation of{' '}
            <bdi className="font-mono break-all">{state.command.connectionId}</bdi> in project{' '}
            <bdi className="font-mono break-all">{state.command.parentNodeId}</bdi> at revision{' '}
            <span className="font-mono">{state.command.expectedRevision.toString()}</span>.
          </p>
          <Button
            type="button"
            variant="destructive"
            className="self-start"
            aria-describedby="revocation-retry"
            onClick={revoke}
          >
            Retry revocation
          </Button>
        </>
      );
    default:
      return null;
  }
}

function ConnectionStatusCard({ directory }: { directory: ReturnType<typeof useDirectory> }) {
  const { project, connectionId, invalidConnection, editConnection, check, canCheck, state } = directory;
  const checking = state.kind === 'checking';
  return (
    <Card>
      <CardHeader>
        <CardTitle>Provider connection</CardTitle>
      </CardHeader>
      <CardContent className="flex flex-col gap-3">
        <form
          className="flex flex-col gap-2"
          onSubmit={(event) => {
            event.preventDefault();
            void check();
          }}
        >
          <Label htmlFor="connection-id">Connection ID</Label>
          <div className="flex flex-col gap-2 sm:flex-row">
            <Textarea
              id="connection-id"
              rows={1}
              className="min-h-8 flex-1 resize-none py-1 font-mono"
              placeholder="Enter the connection ID for this project"
              required
              autoComplete="off"
              spellCheck={false}
              autoCapitalize="none"
              disabled={!project.trim() || state.kind === 'enrolling'}
              aria-invalid={invalidConnection}
              aria-describedby={invalidConnection ? 'connection-id-error' : undefined}
              value={connectionId}
              onChange={(event) => editConnection(event.currentTarget.value)}
            />
            <Button type="submit" variant="outline" disabled={!canCheck}>
              <SearchIcon /> {checking ? 'Checking…' : 'Check connection'}
            </Button>
          </div>
          {invalidConnection ? (
            <p id="connection-id-error" role="alert" className="text-danger-ink text-sm">
              Use up to 256 bytes without whitespace, control characters, periods, asterisks or greater-than signs.
            </p>
          ) : null}
        </form>
        {state.kind === 'status-failed' ? (
          <p role="alert" className="text-danger-ink text-sm">
            {state.message}
          </p>
        ) : null}
        <div aria-live="polite" aria-busy={checking} className="empty:hidden">
          {state.kind === 'checked' || state.kind === 'confirming' ? (
            <>
              <dl className="flex flex-wrap gap-x-8 gap-y-2 text-sm">
                <div>
                  <dt className="text-muted-foreground text-xs">Lifecycle</dt>
                  <dd className="font-medium">{state.status.lifecycle}</dd>
                </div>
                <div>
                  <dt className="text-muted-foreground text-xs">Revision</dt>
                  <dd className="font-mono">{state.status.revision.toString()}</dd>
                </div>
              </dl>
              <p className="text-muted-foreground mt-2 text-xs">Session readiness is checked separately.</p>
            </>
          ) : null}
        </div>
        <RegistrationControls directory={directory} />
        <ActivationControls directory={directory} />
        {state.kind === 'sending' ? (
          <p role="status" className="text-sm">
            Waiting for the Session response…
          </p>
        ) : null}
        {state.kind === 'checked' && state.status.lifecycle === 'Active' ? (
          <SessionControls answer={state.answer} sendPrompt={directory.sendPrompt} />
        ) : null}
        <RevocationControls directory={directory} />
      </CardContent>
    </Card>
  );
}

type HostedSettingsProps = { expectedSession?: PublicAuthConfig['spec']['session']['kind'] };

export default function ProviderSettings(props: { local: true } | ({ local?: false } & HostedSettingsProps)) {
  const features = useDashboardCapabilities();
  if (!props.local) return <HostedSettings expectedSession={props.expectedSession} />;
  return (
    <ThemeProvider>
      <main className="mx-auto flex max-w-2xl flex-col gap-6 px-4 py-8 sm:px-6 sm:py-12">
        <PageHeader
          eyebrow="TrogonAI Console · Local"
          title="LLM Gateway"
          description="Manage your provider connections."
          actions={
            <div className="flex flex-wrap items-center gap-2">
              {features.has('gateway') && (
                <a href="/gateway" className={buttonVariants({ variant: 'outline' })}>
                  Gateway dashboard
                </a>
              )}
              {features.has('sample-dashboard') && (
                <a href="/projects" className={buttonVariants({ variant: 'outline' })}>
                  Dashboard (sample data)
                </a>
              )}
              <ConsoleSignOut />
            </div>
          }
        />
        <LocalAccounts />
      </main>
    </ThemeProvider>
  );
}

function LocalAccounts() {
  const [expanded, setExpanded] = useState(() => !!returnedAccountSlot());
  return (
    <>
      <ChatGPTConnection />
      <div className="flex flex-col gap-3">
        <Button
          type="button"
          variant="outline"
          className="self-start"
          aria-expanded={expanded}
          aria-controls="local-openrouter"
          onClick={() => setExpanded(!expanded)}
        >
          <ProviderAvatar providerId="openrouter" size="sm" />{' '}
          {expanded ? 'Hide OpenRouter' : 'Check OpenRouter access'}
        </Button>
        <div id="local-openrouter" hidden={!expanded}>
          {expanded && (
            <div className="flex flex-col gap-3">
              <PersonalConnection local />
              <p className="text-muted-foreground text-sm">
                The local backend keeps your key for up to one hour while it runs. Disconnect ends local access. Revoke
                the key in{' '}
                <a className="underline" href="https://openrouter.ai/keys" target="_blank" rel="noreferrer">
                  OpenRouter key settings
                </a>
                .
              </p>
            </div>
          )}
        </div>
      </div>
    </>
  );
}

function HostedSettings({ expectedSession }: HostedSettingsProps) {
  const auth = usePublicAuthConfig();
  if (auth.kind !== 'loaded') return <AuthenticationStatus state={auth.kind} />;
  if (expectedSession && auth.config.spec.session.kind !== expectedSession) {
    return <AuthenticationStatus state="error" />;
  }
  const method = auth.config.spec.methods[0];
  return method.kind === 'trusted-proxy' ? (
    <ProxySettings config={auth.config} issuer={method.spec.token.spec.issuer} />
  ) : (
    <DirectorySettings config={auth.config} />
  );
}

function ProxySettings({ config, issuer }: { config: PublicAuthConfig; issuer: string }) {
  const session = useExternalSession(issuer);
  if (session.kind !== 'verified') return <AuthenticationStatus state={session.kind} />;
  return <DirectorySettings config={config} session={session} />;
}

function AuthenticationStatus({ state }: { state: 'loading' | 'error' | 'unavailable' }) {
  return (
    <ThemeProvider>
      <main className="mx-auto flex max-w-4xl flex-col gap-6 px-4 py-8 sm:px-6 sm:py-12">
        <PageHeader eyebrow="Model access" title="Provider settings" />
        <Card aria-label="Authentication configuration" aria-busy={state === 'loading'}>
          <CardContent className="py-4 text-sm">
            {state === 'loading' ? (
              <p role="status">Checking your sign-in…</p>
            ) : (
              <div role="alert" className="flex flex-wrap items-center gap-3">
                <p>
                  {state === 'error'
                    ? 'Authentication configuration is unavailable. The gateway may still be starting.'
                    : 'The proxy could not verify your session. Reload to sign in again.'}
                </p>
                <Button type="button" variant="outline" onClick={() => window.location.reload()}>
                  Reload
                </Button>
              </div>
            )}
          </CardContent>
        </Card>
      </main>
    </ThemeProvider>
  );
}

function DirectorySettings({ config, session }: { config: PublicAuthConfig; session?: VerifiedSession }) {
  const features = useDashboardCapabilities();
  const identity = session?.identity;
  const directory = useDirectory(identity?.sessionTag);
  const sessionLogout = useConsoleSignOut();
  const { state, signedOut, clear, logout, requireSignIn } = directory;
  const signingOut = state.kind === 'signing-out';
  useEffect(() => {
    if (signedOut) session?.invalidate();
  }, [signedOut, session]);
  if (identity && signedOut) return <AuthenticationStatus state="unavailable" />;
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
          {features.has('teams') && (
            <a href="/teams" className={buttonVariants({ variant: 'ghost' })}>
              Agent teams
            </a>
          )}
          {features.has('workflows') && (
            <a href="/workflows" className={buttonVariants({ variant: 'ghost' })}>
              Workflows
            </a>
          )}
          {session ? (
            <>
              <bdi className="min-w-0 truncate text-sm">
                {session.identity.displayName?.trim() || session.identity.subject}
              </bdi>
              <Button type="button" variant="ghost" onClick={() => session.logout(directory.leaveSession)}>
                <LogOutIcon /> Sign out
              </Button>
            </>
          ) : (
            <>
              {!signingOut ? (
                <form action="/auth/login" method="post" onSubmit={directory.startSignIn}>
                  <Button type="submit" variant="outline">
                    {sessionLogout || directory.canSwitchAccount ? 'Switch account' : 'Sign in'}
                  </Button>
                </form>
              ) : null}
              {!signedOut ? (
                <Button type="button" variant="ghost" disabled={signingOut} onClick={sessionLogout ?? logout}>
                  <LogOutIcon /> {signingOut ? 'Signing out…' : 'Sign out'}
                </Button>
              ) : null}
            </>
          )}
        </div>
      </div>
      <main className="mx-auto flex max-w-4xl flex-col gap-6 px-4 py-8 sm:px-6 sm:py-12">
        <PageHeader
          eyebrow="Model access"
          title="Provider settings"
          description="Connect your own account or use a provider configured for your project."
        />
        <AuthenticationConfiguration config={config} />
        {state.kind === 'personal' ? (
          <PersonalConnection
            sessionTag={identity?.sessionTag}
            awaitingConsent={directory.awaitingConsent}
            onBack={() => clear()}
            requireSignIn={requireSignIn}
          />
        ) : state.kind === 'sign-in' && state.personal ? (
          <p role="status" className="text-sm">
            Sign in to view your personal accounts. If you land on project settings, select Connect or manage accounts.
          </p>
        ) : (
          <ProjectConnections directory={directory} />
        )}
      </main>
    </ThemeProvider>
  );
}

function AuthenticationConfiguration({ config }: { config: PublicAuthConfig }) {
  const method = config.spec.methods[0];
  const methodLabel = method.label ?? (method.kind === 'oidc' ? 'OpenID Connect' : 'Trusted proxy');
  const sessionLabel = config.spec.session.kind === 'gateway' ? 'Gateway session' : 'External session';
  return (
    <Card aria-label="Authentication configuration">
      <CardHeader>
        <CardTitle>Authentication</CardTitle>
      </CardHeader>
      <CardContent className="flex flex-col gap-2 text-sm">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <span className="font-medium">{methodLabel}</span>
          <span className="text-muted-foreground">{sessionLabel}</span>
        </div>
        {method.kind === 'oidc' ? (
          <dl className="text-muted-foreground flex flex-col gap-1 text-xs">
            <div className="flex flex-wrap gap-x-2">
              <dt>Issuer</dt>
              <dd className="font-mono break-all">{method.spec.issuer}</dd>
            </div>
            <div className="flex flex-wrap gap-x-2">
              <dt>Client</dt>
              <dd className="font-mono break-all">{method.spec.clientId}</dd>
            </div>
          </dl>
        ) : (
          <p className="text-muted-foreground text-xs">Authentication is provided by the configured trusted proxy.</p>
        )}
      </CardContent>
    </Card>
  );
}

function ProjectConnections({ directory }: { directory: ReturnType<typeof useDirectory> }) {
  const {
    state,
    project,
    provider,
    switchProvider,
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
  } = directory;
  const signingOut = state.kind === 'signing-out';
  const enrolling = state.kind === 'enrolling';
  return (
    <>
      {!signedOut && !signingOut ? (
        <Card>
          <CardHeader className="flex-wrap">
            <CardTitle>Personal account</CardTitle>
            <Button type="button" variant="outline" disabled={directory.busy} onClick={directory.openPersonal}>
              Connect or manage accounts
            </Button>
          </CardHeader>
          <CardContent className="text-muted-foreground text-sm">
            Sign in with your provider using OAuth. Only you can use this connection.
          </CardContent>
        </Card>
      ) : null}
      <Card>
        <CardHeader className="flex-wrap">
          <Segmented
            label="Provider"
            value={provider.providerId}
            disabled={signingOut}
            options={[
              { value: 'bedrock', label: 'Amazon Bedrock' },
              { value: 'openai', label: 'OpenAI Responses' },
            ]}
            onChange={(id) => switchProvider(id === 'openai' ? openAI : bedrock)}
          />
          {provider.providerId === 'bedrock' ? (
            <span className="text-muted-foreground text-sm">
              AWS region <code>{provider.region}</code>
            </span>
          ) : null}
        </CardHeader>
        <CardContent className="flex flex-col gap-3">
          <div className="flex min-w-0 items-center gap-2">
            <ProviderAvatar providerId={provider.providerId} size="sm" />
            <code className="text-muted-foreground text-xs break-all">{provider.baseUrl}</code>
          </div>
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
                Project IDs must be valid UTF-8 and fit within 256 bytes.
              </p>
            ) : null}
          </form>
        </CardContent>
        <CardFooter className="text-muted-foreground text-xs">
          <LockKeyholeIcon className="size-3.5 shrink-0" aria-hidden="true" />
          API keys stay in custody. Only approved references are used.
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
            {state.kind === 'signed-out' ? 'Signed out. ' : null}Sign in to view provider settings for this project.
          </p>
        ) : null}
        {provider.providerId === 'bedrock' ? (
          <BedrockCredentials directory={directory} />
        ) : state.kind === 'loaded' ? (
          <Card>
            <CardHeader>
              <CardTitle>Eligible credentials</CardTitle>
              <span className="text-muted-foreground font-mono text-xs">{state.references.length}</span>
            </CardHeader>
            {state.references.length ? (
              <fieldset>
                <legend className="text-muted-foreground px-4 text-sm">
                  Choose a credential to register a connection.
                </legend>
                <ul className="divide-border divide-y">
                  {state.references.map((reference) => (
                    <ReferenceRow
                      reference={reference}
                      key={reference}
                      selected={state.selected === reference}
                      onSelect={directory.selectCredential}
                    />
                  ))}
                </ul>
              </fieldset>
            ) : (
              <CardContent className="text-muted-foreground text-sm">
                No OpenAI credentials are available for this project. Check the project ID or enroll an approved
                reference below.
              </CardContent>
            )}
          </Card>
        ) : null}
      </section>
      {!signedOut && !signingOut ? <ConnectionStatusCard directory={directory} /> : null}
      {!signedOut && !signingOut && provider.providerId === 'openai' ? (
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
                An operator must first place the key in custody. Use the reference from the approved enrollment plan for
                the project above. Never paste an API key.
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
    </>
  );
}
