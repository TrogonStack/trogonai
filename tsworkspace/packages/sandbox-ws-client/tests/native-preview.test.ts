import { describe, expect, it } from 'vitest';

import { MemorySandboxClient, Sandbox, tenantId } from '../src/index.ts';

describe('native guest preview routing', () => {
  it('returns the gateway preview URL without claiming a direct domain', async () => {
    const client = new MemorySandboxClient();
    const sandbox = await Sandbox.create(client, { tenant: tenantId('preview-tenant') });
    const url = 'https://preview.example.test/v1/preview/lease/3000/token/';
    client.getSandboxDomain = async () => ({ outcome: 'preview_only', url, expires_at: 120 });
    await expect(sandbox.preview(3000)).resolves.toEqual({ url, expiresAt: new Date(120000) });
    await expect(sandbox.domain(3000)).rejects.toThrow('available through sandbox.preview() only');
  });
  it('refuses strict CPU requirements in the in-memory fake', async () => {
    await expect(
      Sandbox.create(new MemorySandboxClient(), {
        tenant: tenantId('cpu-tenant'),
        requiredCapabilities: { needs_cpu_time_limit: true },
      }),
    ).rejects.toMatchObject({ code: 'lease_denied' });
  });
});
