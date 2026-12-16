import { lazy, Suspense } from 'react';
import ReactDOM from 'react-dom/client';

import './styles.css';

const App = lazy(() =>
  window.location.pathname === '/provider-settings' || window.location.pathname === '/provider-settings/'
    ? import('./features/provider-settings/provider-settings')
    : import('./demo'),
);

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
