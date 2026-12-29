import { create, fromBinary, toBinary } from '@bufbuild/protobuf';
import { Code } from '@connectrpc/connect';
import { teams as wire } from '@trogonai/proto';
import { afterEach, expect, it, vi } from 'vitest';

import { membershipClient } from './membership-client';

afterEach(() => {
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

const projectId = 'shop.eu';
const teamId = 'checkout.*';
const tenantId = 'tenant.demo';
const revision = 9007199254740993n;

function reply(bytes: Uint8Array) {
  return new Response(Uint8Array.from(bytes), { headers: { 'content-type': 'application/proto' } });
}

function teamMessage(fields: {
  revision: bigint;
  members?: readonly string[];
  project?: string;
  team?: string;
  tenant?: string;
}) {
  return {
    scope: {
      tenantId: { value: fields.tenant ?? tenantId },
      projectId: { value: fields.project ?? projectId },
      teamId: { value: fields.team ?? teamId },
    },
    revision: fields.revision,
    memberIds: (fields.members ?? []).map((value) => ({ value })),
  };
}

it('rejects blank Agent IDs and non-positive revisions before calling the host', async () => {
  const request = vi.fn<typeof fetch>();
  vi.stubGlobal('fetch', request);
  const client = membershipClient('current');
  await expect(
    client.addMember({
      project: projectId,
      teamId,
      tenant: tenantId,
      agentId: ' ',
      expectedRevision: revision,
      expectedMembers: [],
    }),
  ).rejects.toMatchObject({ code: Code.InvalidArgument });
  await expect(
    client.removeMember({
      project: projectId,
      teamId,
      tenant: tenantId,
      agentId: 'agent:remy',
      expectedRevision: 0n,
      expectedMembers: ['agent:remy'],
    }),
  ).rejects.toMatchObject({ code: Code.InvalidArgument });
  expect(request).not.toHaveBeenCalled();
});

it('rejects add when the Agent is already present and remove when absent', async () => {
  const request = vi.fn<typeof fetch>();
  vi.stubGlobal('fetch', request);
  const client = membershipClient('current');
  await expect(
    client.addMember({
      project: projectId,
      teamId,
      tenant: tenantId,
      agentId: 'agent:remy',
      expectedRevision: revision,
      expectedMembers: ['agent:remy'],
    }),
  ).rejects.toMatchObject({ code: Code.InvalidArgument });
  await expect(
    client.removeMember({
      project: projectId,
      teamId,
      tenant: tenantId,
      agentId: 'agent:sage',
      expectedRevision: revision,
      expectedMembers: ['agent:remy'],
    }),
  ).rejects.toMatchObject({ code: Code.InvalidArgument });
  expect(request).not.toHaveBeenCalled();
});

it('creates an empty team at revision 1 and preserves exact bigint membership edits', async () => {
  const next = revision + 1n;
  const request = vi
    .fn<typeof fetch>()
    .mockResolvedValueOnce(
      reply(
        toBinary(
          wire.CreateTeamResponseSchema,
          create(wire.CreateTeamResponseSchema, { team: teamMessage({ revision: 1n, members: [] }) }),
        ),
      ),
    )
    .mockResolvedValueOnce(
      reply(
        toBinary(
          wire.AddMemberResponseSchema,
          create(wire.AddMemberResponseSchema, {
            team: teamMessage({ revision: next, members: ['agent:quinn', 'agent:remy'] }),
          }),
        ),
      ),
    )
    .mockResolvedValueOnce(
      reply(
        toBinary(
          wire.RemoveMemberResponseSchema,
          create(wire.RemoveMemberResponseSchema, {
            team: teamMessage({ revision: next + 1n, members: ['agent:quinn'] }),
          }),
        ),
      ),
    );
  vi.stubGlobal('fetch', request);
  const client = membershipClient('verified');
  await expect(client.createTeam({ project: projectId, teamId })).resolves.toEqual({
    tenant: tenantId,
    project: projectId,
    teamId,
    revision: 1n,
    members: [],
  });
  await expect(
    client.addMember({
      project: projectId,
      teamId,
      tenant: tenantId,
      agentId: 'agent:remy',
      expectedRevision: revision,
      expectedMembers: ['agent:quinn'],
    }),
  ).resolves.toEqual({
    tenant: tenantId,
    project: projectId,
    teamId,
    revision: next,
    members: ['agent:quinn', 'agent:remy'],
  });
  await expect(
    client.removeMember({
      project: projectId,
      teamId,
      tenant: tenantId,
      agentId: 'agent:remy',
      expectedRevision: next,
      expectedMembers: ['agent:quinn', 'agent:remy'],
    }),
  ).resolves.toEqual({
    tenant: tenantId,
    project: projectId,
    teamId,
    revision: next + 1n,
    members: ['agent:quinn'],
  });

  expect(fromBinary(wire.CreateTeamRequestSchema, request.mock.calls[0]![1]?.body as Uint8Array)).toEqual(
    create(wire.CreateTeamRequestSchema, { projectId: { value: projectId }, teamId: { value: teamId } }),
  );
  expect(fromBinary(wire.AddMemberRequestSchema, request.mock.calls[1]![1]?.body as Uint8Array)).toEqual(
    create(wire.AddMemberRequestSchema, {
      projectId: { value: projectId },
      teamId: { value: teamId },
      agentId: { value: 'agent:remy' },
      expectedRevision: revision,
    }),
  );
  expect(fromBinary(wire.RemoveMemberRequestSchema, request.mock.calls[2]![1]?.body as Uint8Array)).toEqual(
    create(wire.RemoveMemberRequestSchema, {
      projectId: { value: projectId },
      teamId: { value: teamId },
      agentId: { value: 'agent:remy' },
      expectedRevision: next,
    }),
  );
  for (const [, init] of request.mock.calls) {
    const headers = new Headers(init?.headers);
    expect(headers.get('trogonai-session')).toBe('verified');
    expect(headers.has('authorization')).toBe(false);
  }
});

it('rejects responses that drift in scope, revision, or member set', async () => {
  const request = vi
    .fn<typeof fetch>()
    .mockResolvedValueOnce(
      reply(
        toBinary(
          wire.AddMemberResponseSchema,
          create(wire.AddMemberResponseSchema, {
            team: teamMessage({ revision: revision + 2n, members: ['agent:remy'] }),
          }),
        ),
      ),
    )
    .mockResolvedValueOnce(
      reply(
        toBinary(
          wire.AddMemberResponseSchema,
          create(wire.AddMemberResponseSchema, {
            team: teamMessage({ revision: revision + 1n, members: ['agent:sage'], project: 'other' }),
          }),
        ),
      ),
    )
    .mockResolvedValueOnce(
      reply(
        toBinary(
          wire.AddMemberResponseSchema,
          create(wire.AddMemberResponseSchema, {
            team: teamMessage({ revision: revision + 1n, members: ['agent:remy', 'agent:quinn'] }),
          }),
        ),
      ),
    );
  vi.stubGlobal('fetch', request);
  const client = membershipClient('current');
  const input = {
    project: projectId,
    teamId,
    tenant: tenantId,
    agentId: 'agent:remy',
    expectedRevision: revision,
    expectedMembers: [] as const,
  };
  await expect(client.addMember(input)).rejects.toMatchObject({ code: Code.DataLoss });
  await expect(client.addMember(input)).rejects.toMatchObject({ code: Code.DataLoss });
  await expect(client.addMember(input)).rejects.toMatchObject({ code: Code.DataLoss });
});

it('maps session mismatch to unauthenticated without inventing a roster', async () => {
  const request = vi
    .fn<typeof fetch>()
    .mockResolvedValueOnce(new Response(null, { status: 409, headers: { 'TrogonAI-Session': 'mismatch' } }));
  vi.stubGlobal('fetch', request);
  await expect(membershipClient('stale').createTeam({ project: projectId, teamId })).rejects.toMatchObject({
    code: Code.Unauthenticated,
  });
});

it('accepts the service Unicode scalar ordering for opaque Agent IDs', async () => {
  const members = ['agent:\uE000', 'agent:\u{10000}'];
  const message = create(wire.AddMemberResponseSchema, { team: teamMessage({ revision: 3n, members }) });
  vi.stubGlobal(
    'fetch',
    vi.fn<typeof fetch>().mockResolvedValueOnce(reply(toBinary(wire.AddMemberResponseSchema, message))),
  );
  const roster = await membershipClient('current').addMember({
    project: projectId,
    teamId,
    tenant: tenantId,
    agentId: members[1]!,
    expectedRevision: 2n,
    expectedMembers: [members[0]!],
  });
  expect(roster.members).toEqual(members);
});
