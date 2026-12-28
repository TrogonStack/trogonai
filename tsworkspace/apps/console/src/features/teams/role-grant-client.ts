import { isFieldSet } from '@bufbuild/protobuf';
import { Code, ConnectError, createClient } from '@connectrpc/connect';
import { teamRole } from '@trogonai/proto';

import { teamTransport } from './team-transport';

const maxTimestampMs = 8640000000000000n;

export type RoleGrant = {
  agentId: string;
  agentRevision: bigint;
  revision: bigint;
  roles: string[];
  capabilities: string[];
  claimCapacity: bigint;
  expiresAtMs: bigint;
};

/**
 * Point-in-time observation of active unexpired claim reservations for one
 * Agent on this Team. Absent when the host could not scan. Zero reserved is
 * meaningful. Reserved may exceed claim capacity after a reduction. This is
 * not authority and is not provider spend.
 */
export type ClaimReservationsObservation = {
  reservedClaimBudget: bigint;
  observedAtMs: bigint;
};

/**
 * Work totals cover the Team. Delegations, direct messages, and active handoffs
 * cover the selected Agent. Direct-message and handoff counters are optional
 * presence pairs: both set when that limit is observable, otherwise omitted.
 */
export type TeamWorkUsage = {
  policyRevision: bigint;
  expiresAtMs: bigint;
  reservedUnits: bigint;
  unitLimit: bigint;
  activeClaims: bigint;
  claimLimit: bigint;
  completedUnits: bigint;
  cumulativeLimit: bigint;
  outstandingDelegations: bigint;
  delegationLimit: bigint;
  directMessages?: { outstanding: bigint; limit: bigint };
  activeHandoffs?: { active: bigint; limit: bigint };
};

export type RoleGrantRead = RoleGrant & {
  reservations?: ClaimReservationsObservation;
  workUsage?: TeamWorkUsage;
};

export type RoleGrantRef = {
  projectId: string;
  teamId: string;
  agentId: string;
  agentRevision: bigint;
};

export type RoleGrantClient = {
  getRoleGrant(input: RoleGrantRef & { signal?: AbortSignal }): Promise<RoleGrantRead>;
  reduceRoleGrant(
    input: RoleGrantRef & {
      expectedRevision: bigint;
      roles: string[];
      capabilities: string[];
      claimCapacity: bigint;
      expiresAtMs: bigint;
      signal?: AbortSignal;
    },
  ): Promise<RoleGrant>;
  revokeRoleGrant(
    input: RoleGrantRef & {
      expectedRevision: bigint;
      signal?: AbortSignal;
    },
  ): Promise<{ revision: bigint }>;
};

function invalid(message = 'Invalid role grant response.'): never {
  throw new ConnectError(message, Code.DataLoss);
}

function invalidRequest(message = 'Invalid role grant request.'): never {
  throw new ConnectError(message, Code.InvalidArgument);
}

function scope(input: RoleGrantRef) {
  return {
    projectId: { value: input.projectId },
    teamId: { value: input.teamId },
    agentId: { value: input.agentId },
    agentRevision: input.agentRevision,
  };
}

function normalized(values: readonly string[]): string[] | undefined {
  if (values.some((value) => !value.trim() || value !== value.trim())) return undefined;
  if (new Set(values).size !== values.length) return undefined;
  return [...values].sort();
}

function sameStrings(left: readonly string[], right: readonly string[]): boolean {
  if (left.length !== right.length) return false;
  for (let index = 0; index < left.length; index += 1) {
    if (left[index] !== right[index]) return false;
  }
  return true;
}

function grant(view: teamRole.RoleGrantView | undefined, expected: RoleGrantRef): RoleGrant {
  if (!view?.agentId?.value.trim()) invalid();
  if (view.agentId.value !== expected.agentId) invalid();
  if (view.agentRevision !== expected.agentRevision) invalid();
  if (view.revision <= 0n) invalid();
  if (view.expiresAtMs <= 0n || view.expiresAtMs > maxTimestampMs) invalid();
  const roles = normalized(view.roles);
  const capabilities = normalized(view.capabilities);
  if (!roles?.length || !capabilities) invalid();
  return {
    agentId: view.agentId.value,
    agentRevision: view.agentRevision,
    revision: view.revision,
    roles,
    capabilities,
    claimCapacity: view.claimCapacity,
    expiresAtMs: view.expiresAtMs,
  };
}

/**
 * Paired reservation observation on GetRoleGrantResponse. Both absent means
 * unavailable; half-pairs and non-positive timestamps are rejected. Explicit
 * zero reserved is kept with the exact bigint.
 */
function reservations(response: teamRole.GetRoleGrantResponse): ClaimReservationsObservation | undefined {
  const fields = teamRole.GetRoleGrantResponseSchema.field;
  const hasReserved = isFieldSet(response, fields.reservedClaimBudget);
  const hasObserved = isFieldSet(response, fields.reservationsObservedAtMs);
  if (!hasReserved && !hasObserved) return undefined;
  if (!hasReserved || !hasObserved) invalid();
  const observedAtMs = response.reservationsObservedAtMs;
  if (observedAtMs <= 0n || observedAtMs > maxTimestampMs) invalid();
  return {
    reservedClaimBudget: response.reservedClaimBudget,
    observedAtMs,
  };
}

// Shared Work counters must be present, even when a ceiling is zero. A policy
// reduction can leave a valid observation above the new ceiling. Direct-message
// and active-handoff fields are optional on older hosts. A partial or absent
// pair keeps the shared observation and omits that line; the other pair is
// independent.
function workUsage(
  response: teamRole.GetRoleGrantResponse,
  observed: ClaimReservationsObservation | undefined,
): TeamWorkUsage | undefined {
  const responseFields = teamRole.GetRoleGrantResponseSchema.field;
  if (!isFieldSet(response, responseFields.workUsage)) return undefined;
  const usage = response.workUsage;
  if (!usage || !observed) invalid();
  const fields = teamRole.TeamWorkUsageSchema.field;
  for (const field of [
    fields.policyRevision,
    fields.expiresAtMs,
    fields.reservedUnits,
    fields.unitLimit,
    fields.activeClaims,
    fields.claimLimit,
    fields.completedUnits,
    fields.cumulativeLimit,
    fields.outstandingDelegations,
    fields.delegationLimit,
  ]) {
    if (!isFieldSet(usage, field)) invalid();
  }
  if (usage.policyRevision <= 0n) invalid();
  if (usage.expiresAtMs <= observed.observedAtMs) invalid();
  if (usage.reservedUnits < observed.reservedClaimBudget) invalid();
  const direct = isFieldSet(usage, fields.outstandingDirectMessages) && isFieldSet(usage, fields.directMessageLimit);
  const handoffs = isFieldSet(usage, fields.activeHandoffs) && isFieldSet(usage, fields.activeHandoffLimit);
  return {
    policyRevision: usage.policyRevision,
    expiresAtMs: usage.expiresAtMs,
    reservedUnits: usage.reservedUnits,
    unitLimit: usage.unitLimit,
    activeClaims: usage.activeClaims,
    claimLimit: usage.claimLimit,
    completedUnits: usage.completedUnits,
    cumulativeLimit: usage.cumulativeLimit,
    outstandingDelegations: usage.outstandingDelegations,
    delegationLimit: usage.delegationLimit,
    ...(direct && {
      directMessages: { outstanding: usage.outstandingDirectMessages, limit: usage.directMessageLimit },
    }),
    ...(handoffs && {
      activeHandoffs: { active: usage.activeHandoffs, limit: usage.activeHandoffLimit },
    }),
  };
}

export function roleGrantClient(tag: string): RoleGrantClient {
  const client = createClient(teamRole.TeamRoleService, teamTransport(tag));
  return {
    async getRoleGrant(input) {
      if (!input.projectId.trim() || !input.teamId.trim() || !input.agentId.trim()) invalidRequest();
      if (input.agentRevision <= 0n) invalidRequest();
      const response = await client.getRoleGrant(scope(input), { signal: input.signal });
      const verified = grant(response.grant, input);
      const observed = reservations(response);
      const usage = workUsage(response, observed);
      if (observed && usage) return { ...verified, reservations: observed, workUsage: usage };
      if (observed) return { ...verified, reservations: observed };
      return verified;
    },

    async reduceRoleGrant(input) {
      if (!input.projectId.trim() || !input.teamId.trim() || !input.agentId.trim()) invalidRequest();
      if (input.agentRevision <= 0n || input.expectedRevision <= 0n) invalidRequest();
      if (input.claimCapacity < 0n || input.claimCapacity > 0xffffffffffffffffn) invalidRequest();
      if (input.expiresAtMs <= 0n || input.expiresAtMs > maxTimestampMs) invalidRequest();
      const roles = normalized(input.roles);
      const capabilities = normalized(input.capabilities);
      if (!roles || !capabilities || roles.length === 0) invalidRequest();
      const response = await client.reduceRoleGrant(
        {
          ...scope(input),
          expectedRevision: input.expectedRevision,
          roles,
          capabilities,
          claimCapacity: input.claimCapacity,
          expiresAtMs: input.expiresAtMs,
        },
        { signal: input.signal },
      );
      // JetStream revisions are shared across keys in the bucket.
      const verified = grant(response.grant, input);
      if (verified.revision <= input.expectedRevision) {
        throw new ConnectError('Role grant changed.', Code.Aborted);
      }
      if (
        !sameStrings(verified.roles, roles) ||
        !sameStrings(verified.capabilities, capabilities) ||
        verified.claimCapacity !== input.claimCapacity ||
        verified.expiresAtMs !== input.expiresAtMs
      ) {
        invalid();
      }
      return verified;
    },

    async revokeRoleGrant(input) {
      if (!input.projectId.trim() || !input.teamId.trim() || !input.agentId.trim()) invalidRequest();
      if (input.agentRevision <= 0n || input.expectedRevision <= 0n) invalidRequest();
      const response = await client.revokeRoleGrant(
        {
          ...scope(input),
          expectedRevision: input.expectedRevision,
        },
        { signal: input.signal },
      );
      if (response.revision !== input.expectedRevision) {
        throw new ConnectError('Role grant changed.', Code.Aborted);
      }
      return { revision: response.revision };
    },
  };
}
