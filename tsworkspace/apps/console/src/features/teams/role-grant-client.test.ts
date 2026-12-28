import { create, toBinary, fromBinary, isFieldSet } from '@bufbuild/protobuf';
import { Code } from '@connectrpc/connect';
import { teamRole as wire } from '@trogonai/proto';
import { afterEach, expect, it, vi } from 'vitest';

import { roleGrantClient } from './role-grant-client';

afterEach(() => {
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

const grantView = {
  agentId: { value: 'remy' },
  agentRevision: 1n,
  revision: 3n,
  roles: ['tester'],
  capabilities: [],
  claimCapacity: 2n,
  expiresAtMs: 4102444800000n,
};

function reply(bytes: Uint8Array) {
  return new Response(Uint8Array.from(bytes), { headers: { 'content-type': 'application/proto' } });
}

function getResponse(fields: { reservedClaimBudget?: bigint; reservationsObservedAtMs?: bigint } = {}) {
  return create(wire.GetRoleGrantResponseSchema, { grant: grantView, ...fields });
}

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

it('omits absent reservation observation without inventing a zero reserved budget', async () => {
  const input = { projectId: 'shop', teamId: 'checkout', agentId: 'remy', agentRevision: 1n };
  const response = getResponse();
  expect(isFieldSet(response, wire.GetRoleGrantResponseSchema.field.reservedClaimBudget)).toBe(false);
  expect(isFieldSet(response, wire.GetRoleGrantResponseSchema.field.reservationsObservedAtMs)).toBe(false);
  const request = vi
    .fn<typeof fetch>()
    .mockResolvedValueOnce(reply(toBinary(wire.GetRoleGrantResponseSchema, response)));
  vi.stubGlobal('fetch', request);
  await expect(roleGrantClient('current').getRoleGrant(input)).resolves.toEqual({
    agentId: 'remy',
    agentRevision: 1n,
    revision: 3n,
    roles: ['tester'],
    capabilities: [],
    claimCapacity: 2n,
    expiresAtMs: 4102444800000n,
  });
});

it.each([
  { reservedClaimBudget: 0n, reservationsObservedAtMs: 1n },
  { reservedClaimBudget: 2n, reservationsObservedAtMs: 4102444800000n },
  { reservedClaimBudget: 9007199254740993n, reservationsObservedAtMs: 8640000000000000n },
  { reservedClaimBudget: 5n, reservationsObservedAtMs: 42n },
])('preserves exact reservation observation %o', async (observation) => {
  const input = { projectId: 'shop', teamId: 'checkout', agentId: 'remy', agentRevision: 1n };
  const response = getResponse(observation);
  expect(isFieldSet(response, wire.GetRoleGrantResponseSchema.field.reservedClaimBudget)).toBe(true);
  expect(isFieldSet(response, wire.GetRoleGrantResponseSchema.field.reservationsObservedAtMs)).toBe(true);
  const request = vi
    .fn<typeof fetch>()
    .mockResolvedValueOnce(reply(toBinary(wire.GetRoleGrantResponseSchema, response)));
  vi.stubGlobal('fetch', request);
  await expect(roleGrantClient('current').getRoleGrant(input)).resolves.toEqual({
    agentId: 'remy',
    agentRevision: 1n,
    revision: 3n,
    roles: ['tester'],
    capabilities: [],
    claimCapacity: 2n,
    expiresAtMs: 4102444800000n,
    reservations: {
      reservedClaimBudget: observation.reservedClaimBudget,
      observedAtMs: observation.reservationsObservedAtMs,
    },
  });
});

it.each([
  { name: 'reserved only', reservedClaimBudget: 1n },
  { name: 'observed only', reservationsObservedAtMs: 1n },
  { name: 'zero timestamp', reservedClaimBudget: 0n, reservationsObservedAtMs: 0n },
  { name: 'timestamp above Date range', reservedClaimBudget: 1n, reservationsObservedAtMs: 8640000000000001n },
])('rejects incomplete or invalid reservation observation for $name', async ({ name: _name, ...fields }) => {
  const input = { projectId: 'shop', teamId: 'checkout', agentId: 'remy', agentRevision: 1n };
  const request = vi
    .fn<typeof fetch>()
    .mockResolvedValueOnce(reply(toBinary(wire.GetRoleGrantResponseSchema, getResponse(fields))));
  vi.stubGlobal('fetch', request);
  await expect(roleGrantClient('current').getRoleGrant(input)).rejects.toMatchObject({ code: Code.DataLoss });
});

it('keeps reduce available when get omits reservation observation', async () => {
  const input = { projectId: 'shop', teamId: 'checkout', agentId: 'remy', agentRevision: 1n };
  const changes = { roles: ['tester'], capabilities: [], claimCapacity: 1n, expiresAtMs: 4102444800000n };
  const grant = { agentId: { value: 'remy' }, agentRevision: 1n, revision: 4n, ...changes };
  const request = vi
    .fn<typeof fetch>()
    .mockResolvedValueOnce(reply(toBinary(wire.GetRoleGrantResponseSchema, getResponse())))
    .mockResolvedValueOnce(
      reply(toBinary(wire.ReduceRoleGrantResponseSchema, create(wire.ReduceRoleGrantResponseSchema, { grant }))),
    );
  vi.stubGlobal('fetch', request);
  const client = roleGrantClient('current');
  const read = await client.getRoleGrant(input);
  expect(read).not.toHaveProperty('reservations');
  await expect(
    client.reduceRoleGrant({ ...input, ...changes, expectedRevision: read.revision }),
  ).resolves.toMatchObject({ revision: 4n, claimCapacity: 1n });
});
