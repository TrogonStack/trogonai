import { isBoardPath, isDashboardPath } from './dashboard-path';

const returnPath = 'trogonai.console.return-path';

// Hosted mode serves only Board pages and settings, so it remembers and restores Board paths alone.
export function rememberDashboardPath(boardOnly = false) {
  const { pathname, search, hash } = window.location;
  const settings = pathname === '/provider-settings' || pathname === '/provider-settings/';
  const path = settings && !boardOnly ? hash.slice(1) : pathname;
  try {
    sessionStorage.removeItem(returnPath);
    if (boardOnly ? isBoardPath(path) : isDashboardPath(path)) {
      sessionStorage.setItem(returnPath, boardOnly ? pathname + search + hash : path);
    }
  } catch {
    // Without storage, sign-in still returns to Provider Settings.
  }
}

export function takeDashboardUrl(boardOnly = false) {
  const { pathname, search, hash } = window.location;
  // Managed sign-in returns to the personal view; the hosted gateway returns to plain Provider Settings.
  if (pathname !== '/provider-settings' || search !== (boardOnly ? '' : '?view=personal') || hash) return;
  try {
    const path = sessionStorage.getItem(returnPath);
    sessionStorage.removeItem(returnPath);
    if (!path) return;
    // Validate the raw route before URL parsing can normalize dot segments.
    if (boardOnly ? !isBoardPath(path.split(/[?#]/, 1)[0] ?? '') : !isDashboardPath(path)) return;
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
