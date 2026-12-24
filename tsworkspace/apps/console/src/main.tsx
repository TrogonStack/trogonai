import { lazy, Suspense } from 'react';
import ReactDOM from 'react-dom/client';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';

import { ConsoleSession } from './components/console-session';
import { createNatsAdministrationClient } from './features/nats-administration/client';
import { NatsAdministrationClientProvider } from './features/nats-administration/context';
import { sampleData } from './lib/console-mode';
import { dashboardFeature } from './lib/dashboard-features';

import './styles.css';

const ProviderSettings = lazy(() => import('./features/provider-settings/provider-settings'));
const Demo = lazy(() => import('./demo'));
const BoardConsole = lazy(() => import('./board-console'));
const GatewayDashboard = lazy(() => import('./features/gateway-dashboard/gateway-dashboard'));
const AccountLauncher = lazy(() => import('./features/gateway-dashboard/account-launcher'));
const NatsAdministration = lazy(() =>
  import('./screens/nats-administration-screen').then((module) => ({ default: module.NatsAdministrationScreen })),
);

const natsAdministrationClient = createNatsAdministrationClient();
const natsAdministrationQueryClient = new QueryClient({
  defaultOptions: { queries: { retry: false, staleTime: 10_000 } },
});

// Sample data stays in the local demo; a deployed build serves only the Board.
function Console() {
  return sampleData ? <Demo /> : <BoardConsole />;
}

function natsEnvironmentId() {
  const value = new URLSearchParams(window.location.search).get('environmentId');
  return value && value.trim() !== '' ? value : 'production';
}

function NatsAdministrationPage() {
  return (
    <QueryClientProvider client={natsAdministrationQueryClient}>
      <NatsAdministrationClientProvider client={natsAdministrationClient}>
        <NatsAdministration environmentId={natsEnvironmentId()} />
      </NatsAdministrationClientProvider>
    </QueryClientProvider>
  );
}

function HostedPage({
  page,
  expectedSession,
}: {
  page: 'provider-settings' | 'board' | 'nats-administration';
  expectedSession: 'external' | 'gateway';
}) {
  if (page === 'provider-settings') return <ProviderSettings expectedSession={expectedSession} />;
  if (page === 'nats-administration') return <NatsAdministrationPage />;
  return <Console />;
}

function marker(name: string) {
  const entries = document.head.querySelectorAll<HTMLMetaElement>(`meta[name="${name}"]`);
  return entries.length > 1 ? null : entries[0]?.content;
}

function App() {
  const { pathname } = window.location;
  const page = dashboardFeature(pathname);
  const backend = marker('trogonai-provider-backend');
  const local = marker('trogonai-local-oauth');
  const signIn = marker('trogonai-console-sign-in');
  const legacyWorkers = marker('trogonai-worker-access');
  // The relay serves pages whose configured Console-owned upstreams are present.
  if (
    (page === 'provider-settings' || page === 'board' || page === 'nats-administration') &&
    backend === 'relay' &&
    local === undefined &&
    legacyWorkers === undefined
  ) {
    if (signIn === 'trusted-proxy') return <HostedPage page={page} expectedSession="external" />;
    if (signIn === 'required') {
      return (
        <ConsoleSession hosted>
          <HostedPage page={page} expectedSession="gateway" />
        </ConsoleSession>
      );
    }
  }
  if (
    backend !== undefined ||
    local !== 'openrouter' ||
    signIn !== 'required' ||
    legacyWorkers !== undefined ||
    !page ||
    page === 'board'
  ) {
    return (
      <p className="p-6 text-sm" role="alert">
        Console sign-in is not configured for this page.
      </p>
    );
  }

  return (
    <ConsoleSession>
      {page === 'provider-settings' ? (
        <ProviderSettings local />
      ) : page === 'nats-administration' ? (
        <NatsAdministrationPage />
      ) : page === 'gateway' ? (
        <GatewayDashboard />
      ) : page === 'setup' ? (
        <AccountLauncher />
      ) : page === 'sample-dashboard' ? (
        <Demo />
      ) : null}
    </ConsoleSession>
  );
}

const rootElement = document.getElementById('app')!;
if (!rootElement.innerHTML) {
  ReactDOM.createRoot(rootElement).render(
    <Suspense
      fallback={
        <p role="status" className="p-6 text-sm">
          Loading Console…
        </p>
      }
    >
      <App />
    </Suspense>,
  );
}
