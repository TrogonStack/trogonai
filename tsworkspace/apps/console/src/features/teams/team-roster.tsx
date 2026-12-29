import { Code, ConnectError } from '@connectrpc/connect';
import { QueryClient, QueryClientProvider, useQuery } from '@tanstack/react-query';
import { RefreshCwIcon, SearchIcon } from 'lucide-react';
import { useContext, useMemo, useState, type ReactNode } from 'react';

import { ConsoleSessionTag, ConsoleSignOut } from '@/components/console-session';
import { useDashboardCapabilities } from '@/components/dashboard-capabilities';
import { PageHeader } from '@/components/page-header';
import { ThemeProvider } from '@/components/theme-provider';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';
import { useExternalSession, usePublicAuthConfig } from '@/lib/auth-config';

import { TeamChannelPanel } from './channel-panel';
import { HandoffActivityPanel } from './handoff-activity';
import { MemberFlowProvider } from './member-flow-detail';
import { Members } from './members';
import { MembershipPanel } from './membership-panel';
import { rosterClient } from './roster-client';

export const rosterRefresh = { intervalMs: 5_000 };

function SignInNotice() {
  return (
    <div role="alert" className="flex flex-wrap items-center gap-3">
      Your session is no longer valid. Reload to sign in again.
      <Button variant="outline" onClick={() => window.location.reload()}>
        Reload
      </Button>
    </div>
  );
}

function failure(code: Code) {
  switch (code) {
    case Code.PermissionDenied:
      return 'You do not have access to this team.';
    case Code.NotFound:
      return 'No team found. Check the project and team IDs.';
    case Code.InvalidArgument:
      return 'Check the project and team IDs.';
    case Code.DataLoss:
      return 'The roster response could not be verified.';
    default:
      return 'The team roster is unavailable. Try again.';
  }
}

function canRefresh(error: unknown) {
  const code = error && ConnectError.from(error).code;
  return code !== Code.Unauthenticated && code !== Code.PermissionDenied;
}

function Lookup({ tag }: { tag: string }) {
  const membership = useDashboardCapabilities().has('team-membership');
  const getTeam = useMemo(() => rosterClient(tag), [tag]);
  const [project, setProject] = useState('');
  const [team, setTeam] = useState('');
  const [submitted, setSubmitted] = useState(false);
  const [signedOut, setSignedOut] = useState(false);
  const query = useQuery({
    queryKey: ['roster', project, team],
    queryFn: async ({ signal }) => {
      try {
        return await getTeam(project, team, signal);
      } catch (error) {
        if (ConnectError.from(error).code === Code.NotFound) return null;
        throw error;
      }
    },
    enabled: submitted && !signedOut,
    retry: false,
    gcTime: 0,
    networkMode: 'always',
    refetchOnWindowFocus: (current) => canRefresh(current.state.error),
    refetchOnReconnect: (current) => canRefresh(current.state.error),
    refetchInterval: (current) => (canRefresh(current.state.error) ? rosterRefresh.intervalMs : false),
    refetchIntervalInBackground: false,
  });

  const error = query.error && ConnectError.from(query.error).code;
  if (signedOut || error === Code.Unauthenticated) return <SignInNotice />;
  return (
    <>
      <form
        className="bg-card grid items-end gap-4 rounded-lg border p-4 sm:grid-cols-[1fr_1fr_auto]"
        autoComplete="off"
        onSubmit={(event) => {
          event.preventDefault();
          if (submitted) void query.refetch();
          else setSubmitted(true);
        }}
      >
        <Label className="flex-col items-start">
          Project ID
          <Input
            required
            value={project}
            spellCheck={false}
            onChange={(event) => {
              setSubmitted(false);
              setProject(event.target.value);
            }}
          />
        </Label>
        <Label className="flex-col items-start">
          Team ID
          <Input
            required
            value={team}
            spellCheck={false}
            onChange={(event) => {
              setSubmitted(false);
              setTeam(event.target.value);
            }}
          />
        </Label>
        <Button type="submit" disabled={!project || !team || query.isFetching}>
          {submitted ? (
            <>
              <RefreshCwIcon aria-hidden /> Refresh
            </>
          ) : (
            <>
              <SearchIcon aria-hidden /> View roster
            </>
          )}
        </Button>
      </form>
      <div aria-live="polite" className="flex flex-col gap-6">
        {submitted &&
          (query.isPending ? (
            <p role="status">Loading team roster…</p>
          ) : error ? (
            <p role="alert" className="text-danger-ink">
              {failure(error)}
            </p>
          ) : (
            <>
              {membership ? (
                <MembershipPanel
                  tag={tag}
                  project={project}
                  teamId={team}
                  roster={query.data ?? undefined}
                  onChanged={async () => {
                    await query.refetch();
                  }}
                  onUnauthenticated={() => setSignedOut(true)}
                />
              ) : query.data ? (
                <Members roster={query.data} />
              ) : (
                <p role="alert" className="text-danger-ink">
                  {failure(Code.NotFound)}
                </p>
              )}
              {query.data && (
                <MemberFlowProvider>
                  <HandoffActivityPanel
                    key={query.data.revision.toString()}
                    memberIds={query.data.members}
                    project={query.data.project}
                    teamId={query.data.teamId}
                    tag={tag}
                    onUnauthenticated={() => setSignedOut(true)}
                  />
                  <TeamChannelPanel
                    project={query.data.project}
                    teamId={query.data.teamId}
                    tag={tag}
                    onUnauthenticated={() => setSignedOut(true)}
                  />
                </MemberFlowProvider>
              )}
            </>
          ))}
      </div>
    </>
  );
}

function Connected({ tag, actions }: { tag: string; actions: ReactNode }) {
  const features = useDashboardCapabilities();
  const [queries] = useState(() => new QueryClient());
  const links = (
    [
      ['board', '/boards', 'Board'],
      ['workflows', '/workflows', 'Workflows'],
      ['provider-settings', '/provider-settings', 'Provider settings'],
    ] as const
  ).filter(([feature]) => features.has(feature));
  return (
    <QueryClientProvider client={queries}>
      {links.length > 0 && (
        <nav aria-label="Console" className="text-muted-foreground flex flex-wrap gap-4 border-b pb-3">
          {links.map(([feature, href, label]) => (
            <a key={feature} href={href} className="hover:text-foreground hover:underline">
              {label}
            </a>
          ))}
        </nav>
      )}
      <PageHeader
        eyebrow="TrogonAI Console"
        title="Agent teams"
        description="Enter the project ID and team ID to see the roster, handoffs and shared channels."
        actions={actions}
      />
      <Lookup tag={tag} />
    </QueryClientProvider>
  );
}

function ProxySession({ issuer }: { issuer: string }) {
  const session = useExternalSession(issuer, 'teams');
  const [left, setLeft] = useState(false);
  if (session.kind === 'loading') return <p role="status">Checking session…</p>;
  if (session.kind !== 'verified' || left) return <SignInNotice />;
  return (
    <Connected
      key={session.identity.sessionTag}
      tag={session.identity.sessionTag}
      actions={
        <>
          <bdi className="max-w-48 truncate">{session.identity.displayName || session.identity.subject}</bdi>
          <Button variant="ghost" onClick={() => session.logout(() => setLeft(true))}>
            Sign out
          </Button>
        </>
      }
    />
  );
}

function ProxyGate() {
  const auth = usePublicAuthConfig();
  if (auth.kind === 'loading') return <p role="status">Checking sign-in…</p>;
  const method = auth.kind === 'loaded' && auth.config.spec.methods[0];
  if (!method || method.kind !== 'trusted-proxy') return <SignInNotice />;
  return <ProxySession issuer={method.spec.token.spec.issuer} />;
}

export default function TeamRoster() {
  const tag = useContext(ConsoleSessionTag);
  const features = useDashboardCapabilities();
  return (
    <ThemeProvider>
      <main className="mx-auto flex max-w-4xl flex-col gap-6 px-4 py-8 text-sm sm:px-6">
        {!features.has('teams') ? (
          <p role="alert">Team membership is unavailable in this Console.</p>
        ) : tag ? (
          <Connected key={tag} tag={tag} actions={<ConsoleSignOut />} />
        ) : (
          <ProxyGate />
        )}
      </main>
    </ThemeProvider>
  );
}
