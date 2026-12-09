import { describe, expect, it } from 'vitest';

import { providerKindSchema } from '../src/wire.ts';

describe('providerKindSchema', () => {
  it.each(['instabox', 'local_docker', 'docker_sandboxes'])('accepts %s as a provider kind', (kind) => {
    expect(providerKindSchema.parse(kind)).toBe(kind);
  });

  it('accepts celesto as an explicit provider kind', () => {
    expect(providerKindSchema.parse('celesto')).toBe('celesto');
  });
});
