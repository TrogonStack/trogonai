import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { lazy, Suspense, useEffect, useState, type ReactNode } from 'react';
import ReactDOM from 'react-dom/client';

import { ConsoleSession } from './components/console-session';
import { DashboardCapabilities, readConsoleCapabilities } from './components/dashboard-capabilities';
import { createNatsAdministrationClient } from './features/nats-administration/client';
import { NatsAdministrationClientProvider } from './features/nats-administration/context';
import { sampleData } from './lib/console-mode';
import { dashboardFeature, parseDashboardFeatures, type DashboardFeature } from './lib/dashboard-features';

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

// Sample data stays in the local demo; hosted routes use real services.
function Console() {
  return sampleData ? <Demo /> : <BoardConsole />;
}

function NatsAdministrationPage() {
  const environmentId = new URLSearchParams(window.location.search).get('environmentId')?.trim() || 'production';
  return (
    <QueryClientProvider client={natsAdministrationQueryClient}>
      <NatsAdministrationClientProvider client={natsAdministrationClient}>
        <NatsAdministration environmentId={environmentId} />
      </NatsAdministrationClientProvider>
    </QueryClientProvider>
  );
}

function TrustedProxyCapabilities({ children }: { children: ReactNode }) {
  const [state, setState] = useState<
    { kind: 'loading' } | { kind: 'ready'; features: ReadonlySet<DashboardFeature> } | { kind: 'error' }
  >({ kind: 'loading' });

  useEffect(() => {
    const controller = new AbortController();
    void readConsoleCapabilities(AbortSignal.any([controller.signal, AbortSignal.timeout(15_000)])).then(
      (features) => {
        if (!controller.signal.aborted) setState({ kind: 'ready', features });
      },
      () => {
        if (!controller.signal.aborted) setState({ kind: 'error' });
      },
    );
    return () => controller.abort();
  }, []);

  if (state.kind === 'loading') return <p role="status">Checking your Console capabilities…</p>;
  if (state.kind === 'error')
    return <p role="alert">Could not verify your Console capabilities. Reload to try again.</p>;
  return <DashboardCapabilities.Provider value={state.features}>{children}</DashboardCapabilities.Provider>;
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
  if (
    (page === 'provider-settings' || page === 'board' || page === 'workflows' || page === 'nats-administration') &&
    backend === 'relay' &&
    local === undefined &&
    legacyWorkers === undefined
  ) {
    if (signIn === 'trusted-proxy') {
      const modules = marker('trogonai-modules');
      const content =
        page === 'provider-settings' ? (
          <ProviderSettings expectedSession="external" />
        ) : page === 'nats-administration' ? (
          <NatsAdministrationPage />
        ) : (
          <Console />
        );
      if (page === 'nats-administration') return <TrustedProxyCapabilities>{content}</TrustedProxyCapabilities>;
      if (!modules) return content;
      const features = parseDashboardFeatures({ kind: 'DashboardFeatures', spec: { enabled: modules.split(',') } });
      const wrapped = <DashboardCapabilities.Provider value={features}>{content}</DashboardCapabilities.Provider>;
      return wrapped;
    }
    if (signIn === 'required') {
      return (
        <ConsoleSession hosted>
          {page === 'provider-settings' ? (
            <ProviderSettings expectedSession="gateway" />
          ) : page === 'nats-administration' ? (
            <NatsAdministrationPage />
          ) : (
            <Console />
          )}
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
    page === 'board' ||
    page === 'workflows'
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
