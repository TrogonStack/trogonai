import { create, toBinary, fromBinary } from '@bufbuild/protobuf';
import { Code } from '@connectrpc/connect';
import { teamRole as wire } from '@trogonai/proto';
import { afterEach, expect, it, vi } from 'vitest';

import { delegationClient } from './delegation-client';

afterEach(() => {
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

const ceiling = {
  roles: ['reviewer', 'author'],
  capabilities: ['read', 'verify'],
  claimCapacity: 10n,
  expiresAtMs: 4102444800000n,
};

const grant = {
  roles: ['reviewer'],
  capabilities: ['read'],
  claimCapacity: 5n,
  expiresAtMs: 4102444700000n,
};

function reply(bytes: Uint8Array) {
  return new Response(Uint8Array.from(bytes), { headers: { 'content-type': 'application/proto' } });
}

function getResponse(
  fields: Partial<{
    policyRevision: bigint;
    ceiling: typeof ceiling;
    grant: typeof grant;
    closed: boolean;
    canModifyGrant: boolean;
    observedAtMs: bigint;
  }> = {},
) {
  return create(wire.GetDelegationResponseSchema, {
    policyRevision: 2n,
    ceiling,
    grant,
    closed: false,
    canModifyGrant: true,
    observedAtMs: 1700000000000n,
    ...fields,
  });
}

it('rejects grant requests without remaining roles before calling the host', async () => {
  const request = vi.fn<typeof fetch>();
  vi.stubGlobal('fetch', request);
  await expect(
    delegationClient('current').grantDelegation({
      projectId: 'shop.eu',
      teamId: 'checkout.*',
      agentId: 'agent:remy',
      agentRevision: 1n,
      expectedRevision: 1n,
      roles: [],
      capabilities: ['read'],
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
    delegationClient('current').revokeDelegation({
      projectId: 'shop.eu',
      teamId: 'checkout.*',
      agentId: 'agent:remy',
      agentRevision: 1n,
      expectedRevision: 0n,
    }),
  ).rejects.toMatchObject({ code: Code.InvalidArgument });
  expect(request).not.toHaveBeenCalled();
});

it('reads the stored ceiling and grant for the selected revision', async () => {
  const request = vi
    .fn<typeof fetch>()
    .mockResolvedValueOnce(reply(toBinary(wire.GetDelegationResponseSchema, getResponse())));
  vi.stubGlobal('fetch', request);
  await expect(
    delegationClient('verified').getDelegation({
      projectId: 'shop',
      teamId: 'checkout',
      agentId: 'remy',
      agentRevision: 3n,
    }),
  ).resolves.toEqual({
    policyRevision: 2n,
    ceiling: { ...ceiling, roles: ['author', 'reviewer'], capabilities: ['read', 'verify'] },
    grant: { ...grant, roles: ['reviewer'], capabilities: ['read'] },
    closed: false,
    canModifyGrant: true,
    observedAtMs: 1700000000000n,
  });
  expect(fromBinary(wire.GetDelegationRequestSchema, request.mock.calls[0][1]?.body as Uint8Array)).toEqual(
    create(wire.GetDelegationRequestSchema, {
      projectId: { value: 'shop' },
      teamId: { value: 'checkout' },
      agentId: { value: 'remy' },
      agentRevision: 3n,
    }),
  );
  const headers = new Headers(request.mock.calls[0][1]?.headers);
  expect(headers.get('trogonai-session')).toBe('verified');
});

it('keeps the expired grant and the host observation time for revocation', async () => {
  const request = vi.fn<typeof fetch>().mockResolvedValueOnce(
    reply(
      toBinary(
        wire.GetDelegationResponseSchema,
        getResponse({
          grant: { ...grant, expiresAtMs: 1699999999999n },
        }),
      ),
    ),
  );
  vi.stubGlobal('fetch', request);
  const result = await delegationClient('current').getDelegation({
    projectId: 'shop',
    teamId: 'checkout',
    agentId: 'remy',
    agentRevision: 3n,
  });
  expect(result.grant?.expiresAtMs).toBe(1699999999999n);
  expect(result.observedAtMs).toBe(1700000000000n);
});

it('rejects a grant above the ceiling before treating the response as authoritative', async () => {
  const request = vi.fn<typeof fetch>().mockResolvedValueOnce(
    reply(
      toBinary(
        wire.GetDelegationResponseSchema,
        getResponse({
          grant: { ...grant, claimCapacity: 11n },
        }),
      ),
    ),
  );
  vi.stubGlobal('fetch', request);
  await expect(
    delegationClient('current').getDelegation({
      projectId: 'shop',
      teamId: 'checkout',
      agentId: 'remy',
      agentRevision: 3n,
    }),
  ).rejects.toMatchObject({ code: Code.DataLoss });
});

it('accepts a closed policy without inventing a ceiling or grant', async () => {
  const request = vi.fn<typeof fetch>().mockResolvedValueOnce(
    reply(
      toBinary(
        wire.GetDelegationResponseSchema,
        create(wire.GetDelegationResponseSchema, {
          policyRevision: 4n,
          closed: true,
          canModifyGrant: false,
          observedAtMs: 1700000000000n,
        }),
      ),
    ),
  );
  vi.stubGlobal('fetch', request);
  await expect(
    delegationClient('current').getDelegation({
      projectId: 'shop',
      teamId: 'checkout',
      agentId: 'remy',
      agentRevision: 3n,
    }),
  ).resolves.toEqual({
    policyRevision: 4n,
    closed: true,
    canModifyGrant: false,
    observedAtMs: 1700000000000n,
  });
});

it('sends exact selected scope and policy revision on grant, reduce, and revoke', async () => {
  const input = { projectId: 'shop', teamId: 'checkout', agentId: 'remy', agentRevision: 3n };
  const scope = {
    projectId: { value: 'shop' },
    teamId: { value: 'checkout' },
    agentId: { value: 'remy' },
    agentRevision: 3n,
  };
  const changes = { roles: ['reviewer'], capabilities: ['read'], claimCapacity: 5n, expiresAtMs: 4102444700000n };
  const expectedRevision = 9007199254740993n;
  const policyRevision = expectedRevision + 1n;
  const request = vi
    .fn<typeof fetch>()
    .mockResolvedValueOnce(
      reply(
        toBinary(
          wire.GrantDelegationResponseSchema,
          create(wire.GrantDelegationResponseSchema, { policyRevision, grant: changes }),
        ),
      ),
    )
    .mockResolvedValueOnce(
      reply(
        toBinary(
          wire.ReduceDelegationResponseSchema,
          create(wire.ReduceDelegationResponseSchema, {
            policyRevision: policyRevision + 1n,
            grant: { ...changes, claimCapacity: 2n },
          }),
        ),
      ),
    )
    .mockResolvedValueOnce(
      reply(
        toBinary(
          wire.RevokeDelegationResponseSchema,
          create(wire.RevokeDelegationResponseSchema, { policyRevision: policyRevision + 2n }),
        ),
      ),
    );
  vi.stubGlobal('fetch', request);
  const client = delegationClient('verified');
  await expect(client.grantDelegation({ ...input, ...changes, expectedRevision })).resolves.toMatchObject({
    policyRevision,
    grant: changes,
  });
  await expect(
    client.reduceDelegation({ ...input, ...changes, claimCapacity: 2n, expectedRevision: policyRevision }),
  ).resolves.toMatchObject({
    policyRevision: policyRevision + 1n,
    grant: { ...changes, claimCapacity: 2n },
  });
  await expect(client.revokeDelegation({ ...input, expectedRevision: policyRevision + 1n })).resolves.toEqual({
    policyRevision: policyRevision + 2n,
  });
  expect(fromBinary(wire.GrantDelegationRequestSchema, request.mock.calls[0][1]?.body as Uint8Array)).toEqual(
    create(wire.GrantDelegationRequestSchema, { ...scope, ...changes, expectedRevision }),
  );
  expect(fromBinary(wire.ReduceDelegationRequestSchema, request.mock.calls[1][1]?.body as Uint8Array)).toEqual(
    create(wire.ReduceDelegationRequestSchema, {
      ...scope,
      ...changes,
      claimCapacity: 2n,
      expectedRevision: policyRevision,
    }),
  );
  expect(fromBinary(wire.RevokeDelegationRequestSchema, request.mock.calls[2][1]?.body as Uint8Array)).toEqual(
    create(wire.RevokeDelegationRequestSchema, { ...scope, expectedRevision: policyRevision + 1n }),
  );
});

it('rejects mutation responses that skip the next policy revision', async () => {
  const input = {
    projectId: 'shop',
    teamId: 'checkout',
    agentId: 'remy',
    agentRevision: 3n,
    expectedRevision: 2n,
    roles: ['reviewer'],
    capabilities: ['read'],
    claimCapacity: 5n,
    expiresAtMs: 4102444700000n,
  };
  const request = vi.fn<typeof fetch>().mockResolvedValueOnce(
    reply(
      toBinary(
        wire.GrantDelegationResponseSchema,
        create(wire.GrantDelegationResponseSchema, {
          policyRevision: 4n,
          grant: {
            roles: input.roles,
            capabilities: input.capabilities,
            claimCapacity: input.claimCapacity,
            expiresAtMs: input.expiresAtMs,
          },
        }),
      ),
    ),
  );
  vi.stubGlobal('fetch', request);
  await expect(delegationClient('current').grantDelegation(input)).rejects.toMatchObject({ code: Code.Aborted });
});

it('rejects a revoke response that still contains a grant', async () => {
  const request = vi.fn<typeof fetch>().mockResolvedValueOnce(
    reply(
      toBinary(
        wire.RevokeDelegationResponseSchema,
        create(wire.RevokeDelegationResponseSchema, {
          policyRevision: 3n,
          grant: {
            roles: ['reviewer'],
            capabilities: ['read'],
            claimCapacity: 5n,
            expiresAtMs: 4102444700000n,
          },
        }),
      ),
    ),
  );
  vi.stubGlobal('fetch', request);
  await expect(
    delegationClient('current').revokeDelegation({
      projectId: 'shop',
      teamId: 'checkout',
      agentId: 'remy',
      agentRevision: 3n,
      expectedRevision: 2n,
    }),
  ).rejects.toMatchObject({ code: Code.DataLoss });
});

it('distinguishes an explicit zero capacity from a missing field', async () => {
  const scope = { projectId: 'shop', teamId: 'checkout', agentId: 'remy', agentRevision: 3n };
  const missing = getResponse();
  missing.grant = create(wire.DelegationBoundSchema, {
    roles: grant.roles,
    capabilities: grant.capabilities,
    expiresAtMs: grant.expiresAtMs,
  });
  vi.stubGlobal(
    'fetch',
    vi
      .fn<typeof fetch>()
      .mockResolvedValueOnce(reply(toBinary(wire.GetDelegationResponseSchema, missing)))
      .mockResolvedValueOnce(
        reply(toBinary(wire.GetDelegationResponseSchema, getResponse({ grant: { ...grant, claimCapacity: 0n } }))),
      ),
  );
  const client = delegationClient('current');
  await expect(client.getDelegation(scope)).rejects.toMatchObject({ code: Code.DataLoss });
  await expect(client.getDelegation(scope)).resolves.toMatchObject({ grant: { claimCapacity: 0n } });
});
