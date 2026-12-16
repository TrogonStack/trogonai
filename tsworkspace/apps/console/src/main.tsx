import { lazy, Suspense } from 'react';
import ReactDOM from 'react-dom/client';

import { localConsole } from './lib/local-console';

import './styles.css';

const ProviderSettings = lazy(() => import('./features/provider-settings/provider-settings'));
const Demo = lazy(() => import('./demo'));
const GatewayDashboard = import.meta.env.DEV
  ? lazy(() => import('./features/gateway-dashboard/gateway-dashboard'))
  : null;

const AccountLauncher = import.meta.env.DEV
  ? lazy(() => import('./features/gateway-dashboard/account-launcher'))
  : null;

function App() {
  const { pathname } = window.location;
  if (pathname === '/provider-settings' || pathname === '/provider-settings/') {
    return AccountLauncher && localConsole ? <AccountLauncher /> : <ProviderSettings />;
  }
  if (GatewayDashboard && localConsole && pathname === '/') return <GatewayDashboard />;
  return <Demo />;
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
