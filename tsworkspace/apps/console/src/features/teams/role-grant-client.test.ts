import { create, toBinary, fromBinary } from '@bufbuild/protobuf';
import { Code } from '@connectrpc/connect';
import { teamRole as wire } from '@trogonai/proto';
import { afterEach, expect, it, vi } from 'vitest';

import { roleGrantClient } from './role-grant-client';

afterEach(() => {
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

it('rejects reduce requests without remaining roles before calling the host', async () => {
  const request = vi.fn<typeof fetch>();
  vi.stubGlobal('fetch', request);
  await expect(
    roleGrantClient('current').reduceRoleGrant({
      projectId: 'shop.eu',
      teamId: 'checkout.*',
      agentId: 'agent:remy',
      agentRevision: 1n,
      expectedRevision: 1n,
      roles: [],
      capabilities: ['verify'],
      claimCapacity: 1n,
      expiresAtMs: 1n,
    }),
  ).rejects.toMatchObject({ code: Code.InvalidArgument });
  expect(request).not.toHaveBeenCalled();
});

it('rejects reduce requests with blank role names before calling the host', async () => {
  const request = vi.fn<typeof fetch>();
  vi.stubGlobal('fetch', request);
  await expect(
    roleGrantClient('current').reduceRoleGrant({
      projectId: 'shop.eu',
      teamId: 'checkout.*',
      agentId: 'agent:remy',
      agentRevision: 1n,
      expectedRevision: 1n,
      roles: ['author', ''],
      capabilities: [],
      claimCapacity: 1n,
      expiresAtMs: 1n,
    }),
  ).rejects.toMatchObject({ code: Code.InvalidArgument });
  expect(request).not.toHaveBeenCalled();
});

it('rejects revoke requests without a positive expected revision before calling the host', async () => {
  const request = vi.fn<typeof fetch>();
  vi.stubGlobal('fetch', request);
  await expect(
    roleGrantClient('current').revokeRoleGrant({
      projectId: 'shop.eu',
      teamId: 'checkout.*',
      agentId: 'agent:remy',
      agentRevision: 1n,
      expectedRevision: 0n,
    }),
  ).rejects.toMatchObject({ code: Code.InvalidArgument });
  expect(request).not.toHaveBeenCalled();
});

it('accepts nonconsecutive bucket revisions and sends only the selected scope and grant changes', async () => {
  const input = { projectId: 'shop', teamId: 'checkout', agentId: 'remy', agentRevision: 1n };
  const scope = {
    projectId: { value: 'shop' },
    teamId: { value: 'checkout' },
    agentId: { value: 'remy' },
    agentRevision: 1n,
  };
  const changes = { roles: ['tester'], capabilities: [], claimCapacity: 2n, expiresAtMs: 4102444800000n };
  const expectedRevision = 9007199254740993n;
  const revision = expectedRevision + 7n;
  const grant = { agentId: scope.agentId, agentRevision: 1n, revision, ...changes };
  const reply = (bytes: Uint8Array) =>
    new Response(Uint8Array.from(bytes), { headers: { 'content-type': 'application/proto' } });
  const request = vi
    .fn<typeof fetch>()
    .mockResolvedValueOnce(
      reply(toBinary(wire.ReduceRoleGrantResponseSchema, create(wire.ReduceRoleGrantResponseSchema, { grant }))),
    )
    .mockResolvedValueOnce(
      reply(toBinary(wire.RevokeRoleGrantResponseSchema, create(wire.RevokeRoleGrantResponseSchema, { revision }))),
    )
    .mockResolvedValueOnce(
      reply(
        toBinary(
          wire.GetRoleGrantResponseSchema,
          create(wire.GetRoleGrantResponseSchema, { grant: { ...grant, agentRevision: 2n } }),
        ),
      ),
    );
  vi.stubGlobal('fetch', request);
  const client = roleGrantClient('verified');
  await expect(client.reduceRoleGrant({ ...input, ...changes, expectedRevision })).resolves.toMatchObject({ revision });
  await expect(client.revokeRoleGrant({ ...input, expectedRevision: revision })).resolves.toEqual({ revision });
  await expect(client.getRoleGrant(input)).rejects.toMatchObject({ code: Code.DataLoss });
  expect(fromBinary(wire.ReduceRoleGrantRequestSchema, request.mock.calls[0][1]?.body as Uint8Array)).toEqual(
    create(wire.ReduceRoleGrantRequestSchema, { ...scope, ...changes, expectedRevision }),
  );
  for (const [, init] of request.mock.calls) {
    const headers = new Headers(init?.headers);
    expect(headers.get('trogonai-session')).toBe('verified');
    expect(headers.has('authorization')).toBe(false);
  }
});
