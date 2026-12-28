import { afterEach, expect, it } from 'vitest';

import { rememberDashboardPath, takeDashboardPath, takeDashboardUrl } from './dashboard-return';

afterEach(() => {
  sessionStorage.clear();
  window.history.replaceState(null, '', '/');
});

it('restores a local NATS Administration environment query after sign-in', () => {
  window.history.replaceState(null, '', '/nats-administration?environmentId=staging');
  rememberDashboardPath();

  window.history.replaceState(null, '', '/provider-settings?view=personal');
  expect(takeDashboardPath(new Set(['nats-administration']))).toBe('/nats-administration?environmentId=staging');
});

it('restores hosted Workflows and Board destinations after sign-in', () => {
  window.history.replaceState(null, '', '/workflows');
  rememberDashboardPath(true);
  window.history.replaceState(null, '', '/provider-settings');
  expect(takeDashboardUrl(true)).toBe(`${window.location.origin}/workflows`);

  window.history.replaceState(null, '', '/boards/demo/issues/issue-1');
  rememberDashboardPath(true);
  window.history.replaceState(null, '', '/provider-settings');
  expect(takeDashboardUrl(true)).toBe(`${window.location.origin}/boards/demo/issues/issue-1`);
});

it.each([
  '/nats-administration?environmentId=staging&extra=true',
  '/nats-administration?environmentId=staging#fragment',
])('rejects an unsafe NATS return path %s', (path) => {
  sessionStorage.setItem('trogonai.console.return-path', path);
  window.history.replaceState(null, '', '/provider-settings?view=personal');
  expect(takeDashboardPath(new Set(['nats-administration']))).toBeUndefined();
});
