import { Code } from '@connectrpc/connect';
import { afterEach, expect, it, vi } from 'vitest';

import { directRoutesClient } from './direct-routes-client';

afterEach(() => {
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

it('rejects mesh sets that carry a supervisor id before calling the host', async () => {
  const request = vi.fn<typeof fetch>();
  vi.stubGlobal('fetch', request);
  await expect(
    directRoutesClient('current').setDirectRoutes({
      projectId: 'shop.eu',
      teamId: 'checkout.*',
      expectedRevision: 1n,
      requestId: 'req-1',
      mode: 'mesh',
      supervisorAgentId: 'agent:remy',
    }),
  ).rejects.toMatchObject({ code: Code.InvalidArgument });
  expect(request).not.toHaveBeenCalled();
});

it('rejects supervisor sets without a lead before calling the host', async () => {
  const request = vi.fn<typeof fetch>();
  vi.stubGlobal('fetch', request);
  await expect(
    directRoutesClient('current').setDirectRoutes({
      projectId: 'shop.eu',
      teamId: 'checkout.*',
      expectedRevision: 1n,
      requestId: 'req-1',
      mode: 'supervisor',
      supervisorAgentId: '',
    }),
  ).rejects.toMatchObject({ code: Code.InvalidArgument });
  expect(request).not.toHaveBeenCalled();
});
