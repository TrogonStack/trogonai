import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { useContext, useMemo, useState } from 'react';

import { ConsoleSessionTag } from '@/components/console-session';
import { useDashboardCapabilities } from '@/components/dashboard-capabilities';
import { Button } from '@/components/ui/button';
import { useExternalSession, usePublicAuthConfig } from '@/lib/auth-config';

import { workflowClient } from './client';
import { Workflows } from './workflows';

export function WorkflowGate() {
  const tag = useContext(ConsoleSessionTag);
  const features = useDashboardCapabilities();
  if (!features.has('workflows')) return <p role="alert">Workflows is unavailable in this Console.</p>;
  return tag ? <Connected tag={tag} /> : <ProxyGate />;
}

function Notice() {
  return (
    <div className="flex items-center gap-3 text-sm">
      <p role="alert">Your workflow session is no longer valid. Reload to sign in again.</p>
      <Button variant="outline" onClick={() => window.location.reload()}>
        Reload
      </Button>
    </div>
  );
}

function ProxyGate() {
  const auth = usePublicAuthConfig();
  if (auth.kind === 'loading') return <p role="status">Checking sign-in…</p>;
  const method = auth.kind === 'loaded' && auth.config.spec.methods[0];
  if (!method || method.kind !== 'trusted-proxy') return <Notice />;
  return <ProxySession issuer={method.spec.token.spec.issuer} />;
}

function ProxySession({ issuer }: { issuer: string }) {
  const session = useExternalSession(issuer, 'workflows');
  const [left, setLeft] = useState(false);
  if (session.kind === 'loading') return <p role="status">Checking session…</p>;
  if (session.kind !== 'verified' || left) return <Notice />;
  return (
    <div className="flex flex-col gap-3">
      <div className="flex items-center justify-end gap-2 text-sm">
        <bdi className="truncate">{session.identity.displayName || session.identity.subject}</bdi>
        <Button variant="ghost" onClick={() => session.logout(() => setLeft(true))}>
          Sign out
        </Button>
      </div>
      <Connected key={session.identity.sessionTag} tag={session.identity.sessionTag} />
    </div>
  );
}

function Connected({ tag }: { tag: string }) {
  const [refused, setRefused] = useState(false);
  // Dispose of the run and recipe cache with this sign-in.
  const [queries] = useState(() => new QueryClient({ defaultOptions: { queries: { retry: false } } }));
  const client = useMemo(() => workflowClient(tag, () => setRefused(true)), [tag]);
  if (refused) return <Notice />;
  return (
    <QueryClientProvider client={queries}>
      <Workflows client={client} />
    </QueryClientProvider>
  );
}
