import { dashboardFeature, type DashboardFeature } from './dashboard-features';
import { isDashboardPath } from './dashboard-path';

const returnPath = 'trogonai.console.return-path';

export function rememberDashboardPath() {
  const { pathname, hash } = window.location;
  const path = pathname === '/provider-settings' || pathname === '/provider-settings/' ? hash.slice(1) : pathname;
  try {
    sessionStorage.removeItem(returnPath);
    if (isDashboardPath(path)) sessionStorage.setItem(returnPath, path);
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
