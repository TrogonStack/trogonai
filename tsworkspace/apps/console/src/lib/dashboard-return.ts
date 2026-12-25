import { dashboardFeature, type DashboardFeature } from './dashboard-features';
import { isBoardPath, isDashboardPath } from './dashboard-path';

const returnPath = 'trogonai.console.return-path';

// Hosted Board sign-in may begin at Provider Settings with a Board fragment.
export function rememberDashboardPath(boardOnly = false) {
  const { pathname, search, hash } = window.location;
  const settings = pathname === '/provider-settings' || pathname === '/provider-settings/';
  const path = settings && !boardOnly ? hash.slice(1) : pathname;
  try {
    sessionStorage.removeItem(returnPath);
    const rawPath = path.split(/[?#]/, 1)[0] ?? '';
    const valid = boardOnly
      ? isBoardPath(rawPath) || rawPath === '/nats-administration'
      : isDashboardPath(path) || (rawPath === '/nats-administration' && isDashboardPath(rawPath));
    if (valid) {
      const destination =
        boardOnly && isBoardPath(rawPath)
          ? pathname + search + hash
          : !settings && rawPath === '/nats-administration'
            ? rawPath + search
            : path;
      sessionStorage.setItem(returnPath, destination);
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

export function takeDashboardUrl(boardOnly = false) {
  const { pathname, search, hash } = window.location;
  if (pathname !== '/provider-settings' || search !== (boardOnly ? '' : '?view=personal') || hash) return;
  try {
    const path = sessionStorage.getItem(returnPath);
    sessionStorage.removeItem(returnPath);
    if (!path) return;
    // Validate the raw route before URL parsing can normalize dot segments.
    const rawPath = path.split(/[?#]/, 1)[0] ?? '';
    if (boardOnly ? !isBoardPath(rawPath) && rawPath !== '/nats-administration' : !isDashboardPath(path)) return;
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
