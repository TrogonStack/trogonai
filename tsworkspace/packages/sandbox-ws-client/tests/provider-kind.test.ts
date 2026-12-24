import { describe, expect, it } from 'vitest';

import { providerKindSchema } from '../src/wire.ts';

describe('providerKindSchema', () => {
  it.each(['instabox', 'local_docker', 'docker_sandboxes'])('accepts %s as a provider kind', (kind) => {
    expect(providerKindSchema.parse(kind)).toBe(kind);
  });

  it.each(['celesto', 'virtax'])('accepts %s as an explicit provider kind', (kind) => {
    expect(providerKindSchema.parse(kind)).toBe(kind);
  });
});
