import { lazy, Suspense } from 'react';
import ReactDOM from 'react-dom/client';

import { ConsoleSession } from './components/console-session';
import { sampleData } from './lib/console-mode';
import { dashboardFeature } from './lib/dashboard-features';

import './styles.css';

const ProviderSettings = lazy(() => import('./features/provider-settings/provider-settings'));
const Demo = lazy(() => import('./demo'));
const BoardConsole = lazy(() => import('./board-console'));
const GatewayDashboard = lazy(() => import('./features/gateway-dashboard/gateway-dashboard'));
const AccountLauncher = lazy(() => import('./features/gateway-dashboard/account-launcher'));

// Sample data stays in the local demo; a deployed build serves only the Board.
function Console() {
  return sampleData ? <Demo /> : <BoardConsole />;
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
  // The relay serves Provider Settings and Board pages when their configured upstreams are present.
  if (
    (page === 'provider-settings' || page === 'board') &&
    backend === 'relay' &&
    local === undefined &&
    legacyWorkers === undefined
  ) {
    if (signIn === 'trusted-proxy')
      return page === 'provider-settings' ? <ProviderSettings expectedSession="external" /> : <Console />;
    if (signIn === 'required') {
      return (
        <ConsoleSession hosted>
          {page === 'provider-settings' ? <ProviderSettings expectedSession="gateway" /> : <Console />}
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
