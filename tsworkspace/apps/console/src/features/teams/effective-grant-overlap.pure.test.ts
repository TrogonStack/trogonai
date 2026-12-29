import { expect, it } from 'vitest';

import { effectiveGrantOverlap } from './effective-grant-overlap';

it('keeps only shared roles and capabilities with the narrower capacity and earlier expiry', () => {
  expect(
    effectiveGrantOverlap(
      {
        roles: ['author', 'publisher', 'reviewer'],
        capabilities: ['draft', 'ship', 'verify'],
        claimCapacity: 8n,
        expiresAtMs: 4_102_444_800_000n,
      },
      {
        roles: ['author', 'reviewer'],
        capabilities: ['ship', 'verify'],
        claimCapacity: 3n,
        expiresAtMs: 4_102_444_700_000n,
      },
    ),
  ).toEqual({
    roles: ['author', 'reviewer'],
    capabilities: ['ship', 'verify'],
    claimCapacity: 3n,
    expiresAtMs: 4_102_444_700_000n,
  });
});

it('preserves assignment order and reports empty shared roles without inventing terms', () => {
  expect(
    effectiveGrantOverlap(
      {
        roles: ['reviewer', 'author'],
        capabilities: ['verify'],
        claimCapacity: 2n,
        expiresAtMs: 100n,
      },
      {
        roles: ['publisher'],
        capabilities: ['ship'],
        claimCapacity: 9n,
        expiresAtMs: 200n,
      },
    ),
  ).toEqual({
    roles: [],
    capabilities: [],
    claimCapacity: 2n,
    expiresAtMs: 100n,
  });
});

it('does not treat reservations or missing sides as capacity', () => {
  const overlap = effectiveGrantOverlap(
    {
      roles: ['author'],
      capabilities: [],
      claimCapacity: 0n,
      expiresAtMs: 50n,
    },
    {
      roles: ['author'],
      capabilities: ['verify'],
      claimCapacity: 0n,
      expiresAtMs: 50n,
    },
  );
  expect(overlap.claimCapacity).toBe(0n);
  expect(overlap.capabilities).toEqual([]);
});
