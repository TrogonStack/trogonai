import { dashboardFeature, type DashboardFeature } from './dashboard-features';
import { isBoardPath, isDashboardPath } from './dashboard-path';

const hostedPath = (path: string) =>
  isBoardPath(path) || ['workflows', 'teams'].includes(dashboardFeature(path, true) ?? '');

const returnPath = 'trogonai.console.return-path';

// Hosted Board sign-in may begin at Provider Settings with a Board fragment.
export function rememberDashboardPath(hosted = false) {
  const { pathname, search, hash } = window.location;
  const settings = pathname === '/provider-settings' || pathname === '/provider-settings/';
  const path = settings && !hosted ? hash.slice(1) : pathname;
  try {
    sessionStorage.removeItem(returnPath);
    if (hosted ? hostedPath(path) : isDashboardPath(path)) {
      sessionStorage.setItem(returnPath, hosted ? pathname + search + hash : path);
    }
  } catch {
    // Without storage, sign-in still returns to Provider Settings.
  }
}

export function takeDashboardPath(features: ReadonlySet<DashboardFeature>) {
  const { pathname, search, hash } = window.location;
  if (pathname !== '/provider-settings' || search !== '?view=personal' || hash) return;
  try {
    const path = sessionStorage.getItem(returnPath);
    sessionStorage.removeItem(returnPath);
    if (!path || !isDashboardPath(path)) return;
    const feature = dashboardFeature(path);
    if (feature && features.has(feature)) return path;
  } catch {
    return;
  }
}

export function takeDashboardUrl(hosted = false) {
  const { pathname, search, hash } = window.location;
  // The server redirects sign-in to an enabled page when Provider Settings is disabled.
  const returned =
    pathname === '/provider-settings' ||
    (hosted && (pathname === '/boards' || pathname === '/workflows' || pathname === '/teams'));
  if (!returned || search !== (hosted ? '' : '?view=personal') || hash) return;
  try {
    const path = sessionStorage.getItem(returnPath);
    sessionStorage.removeItem(returnPath);
    if (!path || path === pathname) return;
    // Validate the raw route before URL parsing can normalize dot segments.
    const rawPath = path.split(/[?#]/, 1)[0] ?? '';
    if (hosted ? !hostedPath(rawPath) : !isDashboardPath(path)) return;
    return new URL(window.location.origin + path).href;
  } catch {
    return;
  }
}

// Console sign-in always returns to /provider-settings. Carry only the view across that round trip.
export const returnView = 'trogonai.provider-settings.return-view';

export function rememberSettingsView(personal: boolean) {
  try {
    if (personal) sessionStorage.setItem(returnView, 'personal');
    else sessionStorage.removeItem(returnView);
  } catch {
    // Sign-in also works when the user has to reopen personal accounts manually.
  }
}
