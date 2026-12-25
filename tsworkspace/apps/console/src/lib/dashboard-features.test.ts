import { describe, expect, it } from 'vitest';

import { dashboardFeature, parseDashboardFeatures } from './dashboard-features';
import { isDashboardPath } from './dashboard-path';

describe('NATS Administration capability', () => {
  it('publishes the shared feature name and protected route', () => {
    const value = {
      kind: 'DashboardFeatures',
      spec: { enabled: ['provider-settings', 'nats-administration'] },
    };
    expect([...parseDashboardFeatures(value)]).toEqual(['provider-settings', 'nats-administration']);
    expect(isDashboardPath('/nats-administration')).toBe(true);
    expect(dashboardFeature('/nats-administration')).toBe('nats-administration');
  });

  it('keeps the feature dependent on the Console module', () => {
    expect(() =>
      parseDashboardFeatures({ kind: 'DashboardFeatures', spec: { enabled: ['nats-administration'] } }),
    ).toThrow('Console modules require provider-settings');
  });
});
