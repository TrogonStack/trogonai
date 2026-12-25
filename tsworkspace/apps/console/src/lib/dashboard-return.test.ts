import { afterEach, expect, it } from 'vitest';

import { rememberDashboardPath, takeDashboardPath } from './dashboard-return';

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
