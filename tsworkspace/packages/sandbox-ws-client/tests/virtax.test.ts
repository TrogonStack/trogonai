import { describe, expect, it, vi } from 'vitest';

import {
  MemorySandboxClient,
  Sandbox,
  tenantId,
  type CreateSandboxOptions,
  type VirtaxNativeOptions,
} from '../src/index.ts';

const tenant = tenantId('acme');
const options: VirtaxNativeOptions = {
  profile: 'dev',
  command: ['/bin/sleep'],
  args: ['240'],
  stop_signal: 'TERM',
  when_it_ends: 'restart-on-failure',
  most_cpus: 4,
  most_memory_mib: 1024,
  name: 'build-vm',
  labels: { role: 'builder' },
  tags: ['dev'],
  disk_name: 'build-root',
  disk_labels: { role: 'root' },
  disk_tags: ['dev'],
};

describe('Virtax lease options', () => {
  it('keeps all tenant options and defaults to image boot even with an explicit spec', async () => {
    const client = new MemorySandboxClient();
    const lease = vi.spyOn(client, 'lease');
    const spec = {
      image: { kind: 'registry' as const, reference: { registry: 'images.example', repository: 'guest' } },
      workspace: { empty: {} },
      env: { MODE: 'test' },
      user: 'worker',
      working_dir: '/tmp',
      cpu_seconds: 60,
      memory_mib: 768,
    };
    await expect(
      Sandbox.create(client, { tenant, providerPref: ['virtax'], vcpus: 2, spec, native: { virtax: options } }),
    ).rejects.toMatchObject({ code: 'native_passthrough_not_permitted' });
    expect(lease.mock.calls[0][0]).toMatchObject({
      provider_pref: ['virtax'],
      native: { virtax: options },
      spec: { ...spec, boot_mode: 'entrypoint_default', network_policy: 'deny_all', vcpu_millis: 2000 },
    });
    expect(spec).not.toHaveProperty('boot_mode');
  });

  it.each([
    { providerPref: ['mock'], native: { virtax: options } },
    { providerPref: ['virtax', 'mock'], native: { virtax: options } },
    { native: { virtax: { nets: ['unapproved'] } } },
    { native: { virtax: { when_it_ends: 'invalid' } } },
    { native: { virtax: { command: [''] } } },
    { native: { virtax: { args: ['a\0b'] } } },
    { native: { virtax: { labels: { 'trogon-attempt': 'reserved' } } } },
    { native: { virtax: { disk_labels: { 'bad=label': 'x' } } } },
    { native: { virtax: { most_memory_mib: 513 } } },
    { native: { virtax: { most_cpus: 1 } }, vcpus: 2 },
    { native: { virtax: { most_cpus: 1.1 } } },
    { vcpus: 0.5 },
    { networkPolicy: 'allow-all' },
  ])('rejects invalid options before lease dispatch %j', async (invalid) => {
    const client = new MemorySandboxClient();
    const lease = vi.spyOn(client, 'lease');
    const opts = { tenant, providerPref: ['virtax'], ...invalid } as CreateSandboxOptions;
    await expect(Sandbox.create(client, opts)).rejects.toMatchObject({ code: 'invalid_request' });
    expect(lease).not.toHaveBeenCalled();
  });
});
