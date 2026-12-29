import { Code, ConnectError } from '@connectrpc/connect';
import { useQuery, type QueryClient } from '@tanstack/react-query';
import { useEffect } from 'react';

import type { DelegationBound, DelegationClient, DelegationRef } from './delegation-client';
import { delegationFailure } from './delegation-display';
import type { RoleGrantClient, RoleGrantRead, RoleGrantRef } from './role-grant-client';
import { formatExpiry, grantFailure, useGrantExpired } from './role-grant-display';

// The Team host checks current grants and reservations when an Agent claims Work.

export function effectiveGrantOverlap(assignment: DelegationBound, operatorGrant: DelegationBound): DelegationBound {
  const allowedRoles = new Set(operatorGrant.roles);
  const allowedCapabilities = new Set(operatorGrant.capabilities);
  return {
    roles: assignment.roles.filter((role) => allowedRoles.has(role)),
    capabilities: assignment.capabilities.filter((capability) => allowedCapabilities.has(capability)),
    claimCapacity:
      assignment.claimCapacity < operatorGrant.claimCapacity ? assignment.claimCapacity : operatorGrant.claimCapacity,
    expiresAtMs:
      assignment.expiresAtMs < operatorGrant.expiresAtMs ? assignment.expiresAtMs : operatorGrant.expiresAtMs,
  };
}

// Keep these reads independent of the editors so a matching lookup cannot discard a draft.
function overlapKey(kind: 'assignment' | 'delegation', tag: string, scope: RoleGrantRef) {
  return [
    'team-grant-overlap',
    kind,
    tag,
    scope.projectId,
    scope.teamId,
    scope.agentId,
    scope.agentRevision.toString(),
  ] as const;
}

export function resetOverlap(
  queries: QueryClient,
  kind: 'assignment' | 'delegation',
  tag: string,
  scope: RoleGrantRef,
) {
  void queries.resetQueries({ queryKey: overlapKey(kind, tag, scope), exact: true });
}

function useExpired(terms: DelegationBound | undefined, assignment: RoleGrantRead | undefined, observedAtMs?: bigint) {
  const expired = useGrantExpired(terms?.expiresAtMs);
  return (
    expired ||
    (!!terms &&
      ((observedAtMs ?? 0n) >= terms.expiresAtMs ||
        (assignment?.reservations?.observedAtMs ?? 0n) >= terms.expiresAtMs))
  );
}

function EffectiveOverlapObservation({ overlap }: { overlap: DelegationBound }) {
  return (
    <div className="grid gap-1" aria-label="Observed Work limits">
      <span className="text-sm font-medium">Observed Work limits</span>
      {overlap.roles.length === 0 ? (
        <p role="status" className="text-muted-foreground text-xs">
          No shared roles. Work cannot use this Agent revision until the grants overlap.
        </p>
      ) : (
        <p className="text-muted-foreground text-xs">
          Shared roles {overlap.roles.join(', ')}. Shared capabilities {overlap.capabilities.join(', ') || 'none'}.
          Claim capacity limit {overlap.claimCapacity.toString()}. Earliest expiry {formatExpiry(overlap.expiresAtMs)}.
          The host checks both grants again at claim time.
        </p>
      )}
    </div>
  );
}

type AssignmentBesideDelegationProps = {
  tag: string;
  scope: DelegationRef;
  operatorGrant: DelegationBound;
  observedAtMs: bigint;
  client: RoleGrantClient;
  onUnauthenticated: () => void;
};

/**
 * Loads the underlying role assignment for the same Agent revision and shows
 * the observed overlap with a live operator grant. Hides prior terms while
 * refreshing so a stale assignment cannot look like current authority.
 */
export function AssignmentOverlapBesideDelegation({
  tag,
  scope,
  operatorGrant,
  observedAtMs,
  client,
  onUnauthenticated,
}: AssignmentBesideDelegationProps) {
  const query = useQuery({
    queryKey: overlapKey('assignment', tag, scope),
    queryFn: ({ signal }) => client.getRoleGrant({ ...scope, signal }),
    retry: false,
    gcTime: 0,
    networkMode: 'always',
    refetchOnWindowFocus: false,
  });
  const code = query.error && ConnectError.from(query.error).code;
  useEffect(() => {
    if (code === Code.Unauthenticated) onUnauthenticated();
  }, [code, onUnauthenticated]);
  const assignment = query.data;
  const mismatch =
    !!assignment && (assignment.agentId !== scope.agentId || assignment.agentRevision !== scope.agentRevision);
  const assignmentExpired = useExpired(assignment, assignment, observedAtMs);
  const operatorExpired = useExpired(operatorGrant, assignment, observedAtMs);

  if (code === Code.Unauthenticated) return null;
  if (query.isFetching || query.isPending) {
    return (
      <p role="status" className="text-muted-foreground text-sm">
        Loading matching role assignment…
      </p>
    );
  }
  if (code === Code.NotFound) {
    return (
      <p role="status" className="text-muted-foreground text-sm">
        No matching role assignment for this Agent revision. An operator grant alone does not authorize Work.
      </p>
    );
  }
  if (code === Code.PermissionDenied) {
    return (
      <p role="alert" className="text-danger-ink text-sm">
        {grantFailure(code)}
      </p>
    );
  }
  if (code || mismatch) {
    return (
      <p role="alert" className="text-danger-ink text-sm">
        {grantFailure(code || Code.DataLoss)}
      </p>
    );
  }
  if (!assignment || assignmentExpired) {
    return (
      <p role="status" className="text-muted-foreground text-sm">
        The matching role assignment has expired. Refresh after renewal.
      </p>
    );
  }
  if (operatorExpired) {
    return (
      <p role="status" className="text-muted-foreground text-sm">
        The operator grant has expired. Refresh after renewal.
      </p>
    );
  }
  return <EffectiveOverlapObservation overlap={effectiveGrantOverlap(assignment, operatorGrant)} />;
}

type DelegationBesideAssignmentProps = {
  tag: string;
  scope: RoleGrantRef;
  assignment: RoleGrantRead;
  client: DelegationClient;
  onUnauthenticated: () => void;
};

/**
 * Loads the independent operator grant for the same Agent revision and shows
 * the observed overlap with a live role assignment. Missing or expired
 * operator data never invents authority.
 */
export function DelegationOverlapBesideAssignment({
  tag,
  scope,
  assignment,
  client,
  onUnauthenticated,
}: DelegationBesideAssignmentProps) {
  const query = useQuery({
    queryKey: overlapKey('delegation', tag, scope),
    queryFn: ({ signal }) => client.getDelegation({ ...scope, signal }),
    retry: false,
    gcTime: 0,
    networkMode: 'always',
    refetchOnWindowFocus: false,
  });
  const code = query.error && ConnectError.from(query.error).code;
  useEffect(() => {
    if (code === Code.Unauthenticated) onUnauthenticated();
  }, [code, onUnauthenticated]);
  const current = query.data;
  const grant = current?.grant;
  const grantIsExpired = useExpired(grant, assignment, current?.observedAtMs);
  const assignmentExpired = useExpired(assignment, assignment, current?.observedAtMs);

  if (code === Code.Unauthenticated) return null;
  if (query.isFetching || query.isPending) {
    return (
      <p role="status" className="text-muted-foreground text-sm">
        Loading matching operator grant…
      </p>
    );
  }
  if (code === Code.PermissionDenied) {
    return (
      <p role="alert" className="text-danger-ink text-sm">
        {delegationFailure(code)}
      </p>
    );
  }
  if (code === Code.NotFound) {
    return (
      <p role="status" className="text-muted-foreground text-sm">
        No operator delegation policy for this Agent revision. Observed Work limits needs a live operator grant when
        independent approval is required.
      </p>
    );
  }
  if (code || !current) {
    return (
      <p role="alert" className="text-danger-ink text-sm">
        {delegationFailure(code || Code.Unavailable)}
      </p>
    );
  }
  if (current.closed || !current.ceiling || !grant || grantIsExpired) {
    return (
      <p role="status" className="text-muted-foreground text-sm">
        No live operator grant for this Agent revision. The role assignment alone does not authorize Work while
        independent approval is required.
      </p>
    );
  }
  if (assignmentExpired) {
    return (
      <p role="status" className="text-muted-foreground text-sm">
        This role assignment has expired. Refresh after renewal.
      </p>
    );
  }
  return <EffectiveOverlapObservation overlap={effectiveGrantOverlap(assignment, grant)} />;
}
