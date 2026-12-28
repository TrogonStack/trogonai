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

const usageFields = {
  policyRevision: 7n,
  expiresAtMs: 100n,
  reservedUnits: 3n,
  unitLimit: 10n,
  activeClaims: 1n,
  claimLimit: 4n,
  completedUnits: 2n,
  cumulativeLimit: 100n,
  outstandingDelegations: 0n,
  delegationLimit: 4n,
};

type UsageInit = Partial<
  typeof usageFields & {
    outstandingDirectMessages: bigint;
    directMessageLimit: bigint;
    activeHandoffs: bigint;
    activeHandoffLimit: bigint;
  }
>;

function getResponse(
  fields: {
    reservedClaimBudget?: bigint;
    reservationsObservedAtMs?: bigint;
    workUsage?: UsageInit;
  } = {},
) {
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
  expect(read).not.toHaveProperty('workUsage');
  await expect(
    client.reduceRoleGrant({ ...input, ...changes, expectedRevision: read.revision }),
  ).resolves.toMatchObject({ revision: 4n, claimCapacity: 1n });
});

async function readUsage(fields: Parameters<typeof getResponse>[0]) {
  const bytes = toBinary(wire.GetRoleGrantResponseSchema, getResponse(fields));
  vi.stubGlobal('fetch', vi.fn<typeof fetch>().mockResolvedValueOnce(reply(bytes)));
  return roleGrantClient('current').getRoleGrant({
    projectId: 'shop',
    teamId: 'checkout',
    agentId: 'remy',
    agentRevision: 1n,
  });
}

const reservation = { reservedClaimBudget: 1n, reservationsObservedAtMs: 42n };

it('keeps the Agent total when the Team observation is unavailable', async () => {
  const read = await readUsage(reservation);
  expect(read.reservations).toEqual({ reservedClaimBudget: 1n, observedAtMs: 42n });
  expect(read).not.toHaveProperty('workUsage');
});

it.each([
  {
    name: 'explicit zeros',
    workUsage: {
      policyRevision: 1n,
      expiresAtMs: 43n,
      reservedUnits: 0n,
      unitLimit: 0n,
      activeClaims: 0n,
      claimLimit: 0n,
      completedUnits: 0n,
      cumulativeLimit: 0n,
      outstandingDelegations: 0n,
      delegationLimit: 0n,
    },
  },
  {
    name: 'over-limit usage after a cut',
    workUsage: {
      ...usageFields,
      reservedUnits: 12n,
      activeClaims: 5n,
      completedUnits: 90n,
      outstandingDelegations: 6n,
    },
  },
  {
    name: 'uint64 values beyond the safe integer and Date ranges',
    workUsage: {
      ...usageFields,
      policyRevision: 9007199254740993n,
      expiresAtMs: 0xffffffffffffffffn,
      reservedUnits: 9007199254740993n,
      unitLimit: 0xffffffffffffffffn,
      completedUnits: 0xffffffffffffffffn,
    },
  },
])('preserves $name', async ({ workUsage }) => {
  const read = await readUsage({ ...reservation, reservedClaimBudget: 0n, workUsage });
  expect(read.workUsage).toEqual(workUsage);
  expect(read.workUsage).not.toHaveProperty('directMessages');
  expect(read.workUsage).not.toHaveProperty('activeHandoffs');
});

it.each([
  { outstanding: 0n, limit: 0n },
  { outstanding: 9007199254740993n, limit: 0xffffffffffffffffn },
])('preserves direct usage of $outstanding with limit $limit', async ({ outstanding, limit }) => {
  const workUsage = { ...usageFields, outstandingDirectMessages: outstanding, directMessageLimit: limit };
  const read = await readUsage({ ...reservation, workUsage });
  expect(read.workUsage).toEqual({ ...usageFields, directMessages: { outstanding, limit } });
  expect(read.workUsage).not.toHaveProperty('activeHandoffs');
});

it.each([
  { active: 0n, limit: 0n },
  { active: 9007199254740993n, limit: 0xffffffffffffffffn },
])('preserves active handoff usage of $active with limit $limit', async ({ active, limit }) => {
  const workUsage = { ...usageFields, activeHandoffs: active, activeHandoffLimit: limit };
  const read = await readUsage({ ...reservation, workUsage });
  expect(read.workUsage).toEqual({ ...usageFields, activeHandoffs: { active, limit } });
  expect(read.workUsage).not.toHaveProperty('directMessages');
});

it('keeps both optional pairs when both are complete', async () => {
  const workUsage = {
    ...usageFields,
    outstandingDirectMessages: 1n,
    directMessageLimit: 4n,
    activeHandoffs: 2n,
    activeHandoffLimit: 3n,
  };
  const read = await readUsage({ ...reservation, workUsage });
  expect(read.workUsage).toEqual({
    ...usageFields,
    directMessages: { outstanding: 1n, limit: 4n },
    activeHandoffs: { active: 2n, limit: 3n },
  });
});

it.each([{ outstandingDirectMessages: 1n }, { directMessageLimit: 4n }])(
  'keeps shared Team usage and omits incomplete direct usage %o',
  async (partial) => {
    const read = await readUsage({ ...reservation, workUsage: { ...usageFields, ...partial } });
    expect(read.workUsage).toEqual(usageFields);
    expect(read.workUsage).not.toHaveProperty('directMessages');
    expect(read.workUsage).not.toHaveProperty('activeHandoffs');
  },
);

it.each([{ activeHandoffs: 1n }, { activeHandoffLimit: 4n }])(
  'keeps shared Team usage, direct pair, and omits incomplete handoff usage %o',
  async (partial) => {
    const workUsage = {
      ...usageFields,
      outstandingDirectMessages: 1n,
      directMessageLimit: 4n,
      ...partial,
    };
    const read = await readUsage({ ...reservation, workUsage });
    expect(read.workUsage).toEqual({
      ...usageFields,
      directMessages: { outstanding: 1n, limit: 4n },
    });
    expect(read.workUsage).not.toHaveProperty('activeHandoffs');
  },
);

it.each(Object.keys(usageFields))('rejects a Team observation missing %s', async (key) => {
  const workUsage = Object.fromEntries(Object.entries(usageFields).filter(([field]) => field !== key));
  await expect(readUsage({ ...reservation, workUsage })).rejects.toMatchObject({ code: Code.DataLoss });
});

it.each([
  { name: 'missing Agent observation', fields: { workUsage: usageFields } },
  { name: 'Team total below Agent total', fields: { ...reservation, reservedClaimBudget: 5n, workUsage: usageFields } },
  { name: 'zero revision', fields: { ...reservation, workUsage: { ...usageFields, policyRevision: 0n } } },
  { name: 'expired policy', fields: { ...reservation, workUsage: { ...usageFields, expiresAtMs: 42n } } },
])('rejects a Team observation with $name', async ({ fields }) => {
  await expect(readUsage(fields)).rejects.toMatchObject({ code: Code.DataLoss });
});

it('keeps reduce and revoke free of Team Work usage', async () => {
  const input = { projectId: 'shop', teamId: 'checkout', agentId: 'remy', agentRevision: 1n };
  const changes = { roles: ['tester'], capabilities: [], claimCapacity: 1n, expiresAtMs: 4102444800000n };
  const grant = { agentId: { value: 'remy' }, agentRevision: 1n, revision: 4n, ...changes };
  const request = vi
    .fn<typeof fetch>()
    .mockResolvedValueOnce(
      reply(
        toBinary(
          wire.GetRoleGrantResponseSchema,
          getResponse({
            reservedClaimBudget: 1n,
            reservationsObservedAtMs: 42n,
            workUsage: { ...usageFields, expiresAtMs: 100n },
          }),
        ),
      ),
    )
    .mockResolvedValueOnce(
      reply(toBinary(wire.ReduceRoleGrantResponseSchema, create(wire.ReduceRoleGrantResponseSchema, { grant }))),
    )
    .mockResolvedValueOnce(
      reply(toBinary(wire.RevokeRoleGrantResponseSchema, create(wire.RevokeRoleGrantResponseSchema, { revision: 4n }))),
    );
  vi.stubGlobal('fetch', request);
  const client = roleGrantClient('current');
  const read = await client.getRoleGrant(input);
  expect(read.workUsage?.policyRevision).toBe(7n);
  const reduced = await client.reduceRoleGrant({ ...input, ...changes, expectedRevision: read.revision });
  expect(reduced).not.toHaveProperty('workUsage');
  expect(reduced).not.toHaveProperty('reservations');
  await expect(client.revokeRoleGrant({ ...input, expectedRevision: reduced.revision })).resolves.toEqual({
    revision: 4n,
  });
  expect(
    fromBinary(wire.ReduceRoleGrantRequestSchema, request.mock.calls[1][1]?.body as Uint8Array),
  ).not.toHaveProperty('workUsage');
});
