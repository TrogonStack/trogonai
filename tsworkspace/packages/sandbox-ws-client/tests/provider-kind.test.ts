import { describe, expect, it } from 'vitest';

import { providerKindSchema } from '../src/wire.ts';

describe('providerKindSchema', () => {
  it.each(['instabox', 'local_docker', 'docker_sandboxes'])('accepts %s as a provider kind', (kind) => {
    expect(providerKindSchema.parse(kind)).toBe(kind);
  });

  it.each(['celesto', 'virtax', 'wasmkernel'])('accepts %s as an explicit provider kind', (kind) => {
    expect(providerKindSchema.parse(kind)).toBe(kind);
  });

  it.each(['wasm_kernel', 'wasm-kernel', 'WasmKernel'])('rejects %s as a spelling of wasmkernel', (kind) => {
    expect(providerKindSchema.safeParse(kind).success).toBe(false);
  });
});
