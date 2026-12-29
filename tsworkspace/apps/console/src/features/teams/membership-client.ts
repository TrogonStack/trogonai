import { Code, ConnectError, createClient } from '@connectrpc/connect';
import { teams } from '@trogonai/proto';

import type { Roster } from './roster-client';
import { teamTransport } from './team-transport';

type Selection = { project: string; teamId: string; signal?: AbortSignal };
type Change = Selection & {
  tenant: string;
  agentId: string;
  expectedRevision: bigint;
  expectedMembers: readonly string[];
};

export type MembershipClient = {
  createTeam(input: Selection): Promise<Roster>;
  addMember(input: Change): Promise<Roster>;
  removeMember(input: Change): Promise<Roster>;
};

function invalid(message = 'Invalid membership response.'): never {
  throw new ConnectError(message, Code.DataLoss);
}

function invalidRequest(message = 'Invalid membership request.'): never {
  throw new ConnectError(message, Code.InvalidArgument);
}

function opaqueId(value: string) {
  return !!value && value.trim() === value;
}

function uniqueOpaque(values: readonly string[]): string[] | undefined {
  if (values.some((value) => !opaqueId(value))) return undefined;
  if (new Set(values).size !== values.length) return undefined;
  return [...values];
}

// Rust compares UTF-8 strings in Unicode scalar order. JavaScript's default
// sort compares UTF-16 code units, which reverses some non-BMP Agent IDs.
function compareIds(left: string, right: string) {
  let offset = 0;
  while (offset < left.length && offset < right.length) {
    const a = left.codePointAt(offset)!;
    const b = right.codePointAt(offset)!;
    if (a !== b) return a - b;
    offset += a > 0xffff ? 2 : 1;
  }
  return left.length - right.length;
}

function sameMembers(left: readonly string[], right: readonly string[]) {
  if (left.length !== right.length) return false;
  for (let index = 0; index < left.length; index += 1) {
    if (left[index] !== right[index]) return false;
  }
  return true;
}

function expectedAfterAdd(members: readonly string[], agentId: string): string[] | undefined {
  const current = uniqueOpaque(members);
  if (!current || current.includes(agentId)) return undefined;
  return [...current, agentId].sort(compareIds);
}

function expectedAfterRemove(members: readonly string[], agentId: string): string[] | undefined {
  const current = uniqueOpaque(members);
  if (!current || !current.includes(agentId)) return undefined;
  return current.filter((member) => member !== agentId).sort(compareIds);
}

function team(
  view: teams.Team | undefined,
  expected: { project: string; teamId: string; tenant?: string; revision: bigint; members: readonly string[] },
): Roster {
  const tenant = view?.scope?.tenantId?.value;
  const members = view?.memberIds.map((id) => id.value);
  if (
    !tenant ||
    (expected.tenant !== undefined && tenant !== expected.tenant) ||
    view?.scope?.projectId?.value !== expected.project ||
    view.scope.teamId?.value !== expected.teamId ||
    view.revision !== expected.revision ||
    !members ||
    !sameMembers(members, expected.members)
  ) {
    invalid();
  }
  return { tenant, project: expected.project, teamId: expected.teamId, revision: view.revision, members };
}

export function membershipClient(tag: string): MembershipClient {
  const client = createClient(teams.TeamService, teamTransport(tag));
  return {
    async createTeam(input) {
      if (!opaqueId(input.project) || !opaqueId(input.teamId)) invalidRequest();
      const response = await client.createTeam(
        { projectId: { value: input.project }, teamId: { value: input.teamId } },
        { signal: input.signal },
      );
      return team(response.team, {
        project: input.project,
        teamId: input.teamId,
        revision: 1n,
        members: [],
      });
    },

    async addMember(input) {
      if (!opaqueId(input.project) || !opaqueId(input.teamId) || !opaqueId(input.tenant)) invalidRequest();
      if (!opaqueId(input.agentId) || input.expectedRevision <= 0n) invalidRequest();
      const expectedMembers = expectedAfterAdd(input.expectedMembers, input.agentId);
      if (!expectedMembers) invalidRequest();
      const response = await client.addMember(
        {
          projectId: { value: input.project },
          teamId: { value: input.teamId },
          agentId: { value: input.agentId },
          expectedRevision: input.expectedRevision,
        },
        { signal: input.signal },
      );
      return team(response.team, {
        project: input.project,
        teamId: input.teamId,
        tenant: input.tenant,
        revision: input.expectedRevision + 1n,
        members: expectedMembers,
      });
    },

    async removeMember(input) {
      if (!opaqueId(input.project) || !opaqueId(input.teamId) || !opaqueId(input.tenant)) invalidRequest();
      if (!opaqueId(input.agentId) || input.expectedRevision <= 0n) invalidRequest();
      const expectedMembers = expectedAfterRemove(input.expectedMembers, input.agentId);
      if (!expectedMembers) invalidRequest();
      const response = await client.removeMember(
        {
          projectId: { value: input.project },
          teamId: { value: input.teamId },
          agentId: { value: input.agentId },
          expectedRevision: input.expectedRevision,
        },
        { signal: input.signal },
      );
      return team(response.team, {
        project: input.project,
        teamId: input.teamId,
        tenant: input.tenant,
        revision: input.expectedRevision + 1n,
        members: expectedMembers,
      });
    },
  };
}
