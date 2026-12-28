import { Code, ConnectError } from '@connectrpc/connect';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { KeyRoundIcon, RefreshCwIcon } from 'lucide-react';
import { useEffect, useMemo, useState } from 'react';

import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';

import { ReservationObservation } from './claim-reservations';
import type { RoleGrantClient, RoleGrantRead, RoleGrantRef } from './role-grant-client';
import { formatExpiry, grantFailure, useGrantExpired } from './role-grant-display';
import { TeamLimitsObservation } from './team-work-usage';

/** Visible polling cadence for an open grant inspection. Tests may shorten it. */
export const grantInspectionRefresh = { intervalMs: 5_000 };

function grantKey(tag: string, scope: RoleGrantRef) {
  return [
    'team-roster-grant',
    tag,
    scope.projectId,
    scope.teamId,
    scope.agentId,
    scope.agentRevision.toString(),
  ] as const;
}

function matchesScope(grant: RoleGrantRead, scope: RoleGrantRef): boolean {
  return grant.agentId === scope.agentId && grant.agentRevision === scope.agentRevision;
}

type Props = {
  tag: string;
  scope: RoleGrantRef;
  client: RoleGrantClient;
  onUnauthenticated: () => void;
};

/**
 * Read-only role grant detail for a signed Agent presence row. The parent mounts
 * this after Inspect grant; observations and advertised worker terms stay separate.
 */
export function AgentGrantInspection({ tag, scope, client, onUnauthenticated }: Props) {
  const queries = useQueryClient();
  const key = useMemo(
    () => grantKey(tag, scope),
    [tag, scope.projectId, scope.teamId, scope.agentId, scope.agentRevision],
  );
  const [reviewing, setReviewing] = useState(false);
  const [denied, setDenied] = useState(false);
  const [signedOut, setSignedOut] = useState(false);

  const query = useQuery({
    queryKey: key,
    queryFn: ({ signal }) => client.getRoleGrant({ ...scope, signal }),
    enabled: !denied && !signedOut,
    retry: false,
    gcTime: 0,
    networkMode: 'always',
    refetchOnWindowFocus: true,
    refetchInterval: (current) => {
      if (typeof document === 'undefined' || document.visibilityState === 'hidden') return false;
      if (current.state.error) return false;
      return grantInspectionRefresh.intervalMs;
    },
    refetchIntervalInBackground: false,
  });

  useEffect(() => {
    return () => {
      void queries.cancelQueries({ queryKey: key });
      queries.removeQueries({ queryKey: key });
    };
  }, [queries, key]);

  const code = query.error && ConnectError.from(query.error).code;
  useEffect(() => {
    if (code === Code.Unauthenticated) {
      setSignedOut(true);
      onUnauthenticated();
      return;
    }
    if (code === Code.PermissionDenied) setDenied(true);
  }, [code, onUnauthenticated]);

  const mismatch = !!query.data && !matchesScope(query.data, scope);
  const expired = useGrantExpired(query.data?.expiresAtMs);

  useEffect(() => {
    setReviewing(false);
    setDenied(false);
  }, [tag, scope.projectId, scope.teamId, scope.agentId, scope.agentRevision]);

  if (signedOut || code === Code.Unauthenticated) return null;

  const hideGrant = denied || reviewing || mismatch || expired || !!code || query.isPending;
  const grant = hideGrant ? undefined : query.data;
  const loading = (!denied && query.isPending) || reviewing;
  const alertCode = denied ? Code.PermissionDenied : mismatch ? Code.DataLoss : (code ?? undefined);

  const refresh = () => {
    if (signedOut || query.isFetching) return;
    setReviewing(true);
    setDenied(false);
    void query.refetch().finally(() => setReviewing(false));
  };

  return (
    <section
      aria-label="Role grant details"
      aria-live="polite"
      className="bg-muted/40 grid gap-3 rounded-md border p-3"
    >
      <div className="flex flex-wrap items-center gap-2">
        <KeyRoundIcon aria-hidden className="text-primary-ink size-4" />
        <span className="text-sm font-medium">Role grant details</span>
        <bdi className="text-muted-foreground font-mono text-xs wrap-anywhere">{scope.agentId}</bdi>
        <span className="text-muted-foreground font-mono text-xs">Agent revision {scope.agentRevision.toString()}</span>
        <Button
          type="button"
          size="sm"
          variant="outline"
          className="ml-auto"
          disabled={loading || query.isFetching}
          onClick={refresh}
        >
          <RefreshCwIcon aria-hidden /> Refresh grant
        </Button>
      </div>
      {loading ? (
        <p role="status" className="text-sm">
          Loading role grant…
        </p>
      ) : expired && !alertCode ? (
        <p role="status" className="text-danger-ink text-sm">
          This role grant expired. Refresh to check for renewal.
        </p>
      ) : alertCode ? (
        <p role="alert" className="text-danger-ink text-sm">
          {grantFailure(alertCode)}
        </p>
      ) : grant ? (
        <dl className="grid gap-3 sm:grid-cols-2">
          <div className="grid gap-1 sm:col-span-2">
            <dt className="micro text-muted-foreground">Granted roles</dt>
            <dd>
              {grant.roles.length ? (
                <ul aria-label="Granted roles" className="flex flex-wrap gap-2">
                  {grant.roles.map((role) => (
                    <li key={role}>
                      <Badge variant="secondary">
                        <bdi className="wrap-anywhere">{role}</bdi>
                      </Badge>
                    </li>
                  ))}
                </ul>
              ) : (
                <span className="text-muted-foreground text-sm">None</span>
              )}
            </dd>
          </div>
          <div className="grid gap-1 sm:col-span-2">
            <dt className="micro text-muted-foreground">Granted capabilities</dt>
            <dd>
              {grant.capabilities.length ? (
                <ul aria-label="Granted capabilities" className="flex flex-wrap gap-2">
                  {grant.capabilities.map((capability) => (
                    <li key={capability}>
                      <Badge variant="outline">
                        <bdi className="wrap-anywhere">{capability}</bdi>
                      </Badge>
                    </li>
                  ))}
                </ul>
              ) : (
                <span className="text-muted-foreground text-sm">None</span>
              )}
            </dd>
          </div>
          <div className="flex flex-col gap-1">
            <dt className="micro text-muted-foreground">Grant revision</dt>
            <dd className="font-mono text-sm wrap-anywhere">
              <bdi>{grant.revision.toString()}</bdi>
            </dd>
          </div>
          <div className="flex flex-col gap-1">
            <dt className="micro text-muted-foreground">Claim capacity</dt>
            <dd className="font-mono text-sm wrap-anywhere">
              <bdi>{grant.claimCapacity.toString()}</bdi>
            </dd>
          </div>
          <div className="flex flex-col gap-1 sm:col-span-2">
            <dt className="micro text-muted-foreground">Grant expires</dt>
            <dd className="font-mono text-sm wrap-anywhere">
              <bdi>{formatExpiry(grant.expiresAtMs)}</bdi>
            </dd>
          </div>
          <div className="grid gap-1 sm:col-span-2">
            <dt className="micro text-muted-foreground">Claim reservations</dt>
            <dd className="grid gap-2">
              <ReservationObservation capacity={grant.claimCapacity} reservations={grant.reservations} />
              <TeamLimitsObservation grant={grant} />
            </dd>
          </div>
        </dl>
      ) : (
        <p role="status" className="text-sm">
          Role grant details are unavailable.
        </p>
      )}
    </section>
  );
}
