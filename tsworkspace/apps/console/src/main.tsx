import { lazy, Suspense } from 'react';
import ReactDOM from 'react-dom/client';

import { ConsoleSession } from './components/console-session';
import { sampleData } from './lib/console-mode';
import { isBoardPath, isDashboardPath } from './lib/dashboard-path';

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
  const settings = pathname === '/provider-settings' || pathname === '/provider-settings/';
  const backend = marker('trogonai-provider-backend');
  const local = marker('trogonai-local-oauth');
  const signIn = marker('trogonai-console-sign-in');
  const workers = marker('trogonai-worker-access');
  // The relay serves Board pages only when it forwards Board calls.
  if ((settings || isBoardPath(pathname)) && backend === 'relay' && local === undefined && workers === undefined) {
    if (signIn === 'trusted-proxy') return settings ? <ProviderSettings expectedSession="external" /> : <Console />;
    if (signIn === 'required') {
      return (
        <ConsoleSession hosted>
          {settings ? <ProviderSettings expectedSession="gateway" /> : <Console />}
        </ConsoleSession>
      );
    }
  }
  if (
    backend !== undefined ||
    local !== 'openrouter' ||
    signIn !== 'required' ||
    (workers !== undefined && workers !== 'enabled') ||
    (!settings && !isDashboardPath(pathname))
  ) {
    return (
      <p className="p-6 text-sm" role="alert">
        Console sign-in is not configured for this page.
      </p>
    );
  }

  return (
    <ConsoleSession>
      {settings ? (
        <ProviderSettings local />
      ) : pathname === '/gateway' || pathname === '/gateway/' ? (
        <GatewayDashboard />
      ) : pathname === '/setup' || pathname === '/setup/' ? (
        <AccountLauncher />
      ) : (
        <Demo />
      )}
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
