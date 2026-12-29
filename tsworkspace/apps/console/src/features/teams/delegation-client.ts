import { isFieldSet } from '@bufbuild/protobuf';
import { Code, ConnectError, createClient } from '@connectrpc/connect';
import { teamRole } from '@trogonai/proto';

import { teamTransport } from './team-transport';

const maxTimestampMs = 8640000000000000n;

export type DelegationBound = {
  roles: string[];
  capabilities: string[];
  claimCapacity: bigint;
  expiresAtMs: bigint;
};

export type DelegationRef = {
  projectId: string;
  teamId: string;
  agentId: string;
  agentRevision: bigint;
};

export type DelegationRead = {
  policyRevision: bigint;
  ceiling?: DelegationBound;
  // An expired grant remains stored until its operator or issuer revokes it.
  grant?: DelegationBound;
  closed: boolean;
  canModifyGrant: boolean;
  observedAtMs: bigint;
};

export type DelegationMutation = {
  policyRevision: bigint;
  grant?: DelegationBound;
};

type PolicyChange = DelegationRef & { expectedRevision: bigint; signal?: AbortSignal };
type GrantChange = PolicyChange & DelegationBound;

export type DelegationClient = {
  getDelegation(input: DelegationRef & { signal?: AbortSignal }): Promise<DelegationRead>;
  grantDelegation(input: GrantChange): Promise<DelegationMutation>;
  reduceDelegation(input: GrantChange): Promise<DelegationMutation>;
  revokeDelegation(input: PolicyChange): Promise<DelegationMutation>;
};

function invalid(message = 'Invalid delegation response.'): never {
  throw new ConnectError(message, Code.DataLoss);
}

function invalidRequest(message = 'Invalid delegation request.'): never {
  throw new ConnectError(message, Code.InvalidArgument);
}

function scope(input: DelegationRef) {
  if (!input.projectId.trim() || !input.teamId.trim() || !input.agentId.trim() || input.agentRevision <= 0n)
    invalidRequest();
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

function isSubset(left: readonly string[], right: readonly string[]): boolean {
  const allowed = new Set(right);
  return left.every((value) => allowed.has(value));
}

function bound(view: teamRole.DelegationBound | undefined): DelegationBound | undefined {
  if (!view) return undefined;
  const roles = normalized(view.roles);
  const capabilities = normalized(view.capabilities);
  if (!roles || !capabilities) invalid();
  if (roles.length === 0) invalid();
  if (view.expiresAtMs <= 0n || view.expiresAtMs > maxTimestampMs) invalid();
  if (!isFieldSet(view, teamRole.DelegationBoundSchema.field.claimCapacity)) invalid();
  return {
    roles,
    capabilities,
    claimCapacity: view.claimCapacity,
    expiresAtMs: view.expiresAtMs,
  };
}

function withinCeiling(grant: DelegationBound, ceiling: DelegationBound): boolean {
  return (
    isSubset(grant.roles, ceiling.roles) &&
    isSubset(grant.capabilities, ceiling.capabilities) &&
    grant.claimCapacity <= ceiling.claimCapacity &&
    grant.expiresAtMs <= ceiling.expiresAtMs
  );
}

function change(input: PolicyChange) {
  if (input.expectedRevision <= 0n) invalidRequest();
  return { ...scope(input), expectedRevision: input.expectedRevision };
}

function terms(input: GrantChange) {
  if (input.claimCapacity < 0n || input.claimCapacity > 0xffffffffffffffffn) invalidRequest();
  if (input.expiresAtMs <= 0n || input.expiresAtMs > maxTimestampMs) invalidRequest();
  const roles = normalized(input.roles);
  const capabilities = normalized(input.capabilities);
  if (!roles || !capabilities || roles.length === 0) invalidRequest();
  return { ...change(input), roles, capabilities, claimCapacity: input.claimCapacity, expiresAtMs: input.expiresAtMs };
}

function verifiedMutation(
  response: { policyRevision: bigint; grant?: teamRole.DelegationBound },
  expectedRevision: bigint,
  expected?: DelegationBound,
): DelegationMutation {
  if (response.policyRevision !== expectedRevision + 1n) {
    throw new ConnectError('Delegation policy changed.', Code.Aborted);
  }
  if (!expected) {
    if (response.grant !== undefined) invalid();
    return { policyRevision: response.policyRevision };
  }
  if (response.grant === undefined) invalid();
  const grant = bound(response.grant);
  if (!grant) invalid();
  if (
    !sameStrings(grant.roles, expected.roles) ||
    !sameStrings(grant.capabilities, expected.capabilities) ||
    grant.claimCapacity !== expected.claimCapacity ||
    grant.expiresAtMs !== expected.expiresAtMs
  ) {
    invalid();
  }
  return { policyRevision: response.policyRevision, grant };
}

export function delegationClient(tag: string): DelegationClient {
  const client = createClient(teamRole.TeamDelegationService, teamTransport(tag));
  return {
    async getDelegation(input) {
      const response = await client.getDelegation(scope(input), { signal: input.signal });
      const fields = teamRole.GetDelegationResponseSchema.field;
      if (!isFieldSet(response, fields.observedAtMs)) invalid();
      if (response.observedAtMs <= 0n || response.observedAtMs > maxTimestampMs) invalid();
      const hasCeiling = isFieldSet(response, fields.ceiling);
      const hasGrant = isFieldSet(response, fields.grant);
      if (response.closed) {
        if (hasCeiling || hasGrant) invalid();
        if (response.policyRevision === 0n) invalid();
        return {
          policyRevision: response.policyRevision,
          closed: true,
          canModifyGrant: response.canModifyGrant,
          observedAtMs: response.observedAtMs,
        };
      }
      const ceiling = hasCeiling ? bound(response.ceiling) : undefined;
      const grant = hasGrant ? bound(response.grant) : undefined;
      if (hasCeiling !== Boolean(ceiling) || hasGrant !== Boolean(grant)) invalid();
      if (grant && !ceiling) invalid();
      if (ceiling && response.policyRevision === 0n) invalid();
      if (!ceiling && response.policyRevision !== 0n) invalid();
      if (grant && ceiling && !withinCeiling(grant, ceiling)) invalid();
      return {
        policyRevision: response.policyRevision,
        ...(ceiling && { ceiling }),
        ...(grant && { grant }),
        closed: false,
        canModifyGrant: response.canModifyGrant,
        observedAtMs: response.observedAtMs,
      };
    },

    async grantDelegation(input) {
      const request = terms(input);
      const response = await client.grantDelegation(request, { signal: input.signal });
      return verifiedMutation(response, input.expectedRevision, request);
    },

    async reduceDelegation(input) {
      const request = terms(input);
      const response = await client.reduceDelegation(request, { signal: input.signal });
      return verifiedMutation(response, input.expectedRevision, request);
    },

    async revokeDelegation(input) {
      const response = await client.revokeDelegation(change(input), { signal: input.signal });
      return verifiedMutation(response, input.expectedRevision);
    },
  };
}
