import { afterEach, describe, expect, it } from 'vitest';

import { today } from './model';

describe('today', () => {
  const zone = process.env.TZ;
  afterEach(() => {
    process.env.TZ = zone;
  });

  it('uses the local calendar date, not the UTC one', () => {
    process.env.TZ = 'America/Los_Angeles';
    expect(today(new Date('2026-03-02T04:30:00Z'))).toBe('2026-03-01');
    process.env.TZ = 'Asia/Tokyo';
    expect(today(new Date('2026-03-01T20:30:00Z'))).toBe('2026-03-02');
  });
});
