import { describe, expect, it } from 'vitest';

import { providerKindSchema } from '../src/wire.ts';

describe('providerKindSchema', () => {
  it('accepts instabox as a provider kind', () => {
    expect(providerKindSchema.parse('instabox')).toBe('instabox');
  });

  it('accepts celesto as an explicit provider kind', () => {
    expect(providerKindSchema.parse('celesto')).toBe('celesto');
  });
});
