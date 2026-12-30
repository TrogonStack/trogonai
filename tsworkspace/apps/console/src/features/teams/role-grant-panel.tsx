import { Code, ConnectError } from '@connectrpc/connect';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { KeyRoundIcon, RefreshCwIcon } from 'lucide-react';
import { useCallback, useEffect, useMemo, useRef, useState } from 'react';

import { NativeSelect } from '@/components/field';
import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { Card, CardHeader, CardTitle } from '@/components/ui/card';
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog';
import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';

import type { AgentPresence } from './activity-client';
import { ReductionReservationWarning, ReservationObservation } from './claim-reservations';
import type { DelegationClient } from './delegation-client';
import { DelegationOverlapBesideAssignment, resetOverlap } from './effective-grant-overlap';
import { roleGrantClient, type RoleGrantClient, type RoleGrantRead, type RoleGrantRef } from './role-grant-client';
import { formatExpiry, grantExpired, grantFailure, useGrantExpired } from './role-grant-display';
import { TeamLimitsObservation } from './team-work-usage';
import { useTeamMutation } from './use-team-mutation';

type AgentChoice = {
  agentId: string;
  agentRevision: bigint;
};

function grantKey(tag: string, project: string, teamId: string, agentId: string, agentRevision: bigint) {
  return ['team-role-grant', tag, project, teamId, agentId, agentRevision.toString()] as const;
}

function choiceKey(choice: AgentChoice) {
  return JSON.stringify([choice.agentId, choice.agentRevision.toString()]);
}

function listedAgents(agents: readonly AgentPresence[]): AgentChoice[] {
  const seen = new Set<string>();
  const listed: AgentChoice[] = [];
  for (const agent of agents) {
    if (!agent.agentId.trim() || agent.agentRevision <= 0n) continue;
    const key = choiceKey(agent);
    if (seen.has(key)) continue;
    seen.add(key);
    listed.push({ agentId: agent.agentId, agentRevision: agent.agentRevision });
  }
  return listed;
}

type PanelProps = {
  project: string;
  teamId: string;
  tag: string;
  agents: readonly AgentPresence[];
  onUnauthenticated: () => void;
  onGrantInvalidated?: () => void;
  client?: RoleGrantClient;
  /** When independent operator approval is required, load the matching live grant. */
  delegations?: DelegationClient;
};

export function RoleGrantPanel(props: PanelProps) {
  return <RoleGrantView key={JSON.stringify([props.tag, props.project, props.teamId])} {...props} />;
}

function RoleGrantView({
  project,
  teamId,
  tag,
  agents,
  onUnauthenticated,
  onGrantInvalidated,
  client,
  delegations,
}: PanelProps) {
  const transport = useMemo(() => client ?? roleGrantClient(tag), [client, tag]);
  const choices = listedAgents(agents);
  const [selection, select] = useState('');
  const selected = choices.find((agent) => choiceKey(agent) === selection);
  const [loaded, setLoaded] = useState(false);
  const [denied, setDenied] = useState<Code>();
  const deniedOnce = useRef(false);
  useEffect(() => {
    if (!selected) {
      select('');
      setLoaded(false);
    }
  }, [selected]);
  const refuse = useCallback(
    (code: Code) => {
      setDenied(code);
      if (!deniedOnce.current) {
        deniedOnce.current = true;
        onGrantInvalidated?.();
      }
      if (code === Code.Unauthenticated) onUnauthenticated();
    },
    [onGrantInvalidated, onUnauthenticated],
  );
  if (denied === Code.Unauthenticated) return null;
  return (
    <Card>
      <CardHeader>
        <CardTitle className="flex items-center gap-2">
          <KeyRoundIcon aria-hidden className="text-primary-ink size-4" />
          Role grants
        </CardTitle>
      </CardHeader>
      <div className="grid gap-4 p-4">
        {denied ? (
          <p role="alert">{grantFailure(denied)}</p>
        ) : !choices.length ? (
          <p role="status">No current Agent revisions are listed for this team.</p>
        ) : (
          <>
            <div className="flex flex-wrap items-end gap-3">
              <Label className="grid gap-2">
                Agent revision
                <NativeSelect
                  label="Agent revision"
                  value={selected ? selection : ''}
                  options={[
                    { value: '', label: 'Select an Agent revision' },
                    ...choices.map((agent) => ({
                      value: choiceKey(agent),
                      label: agent.agentId + ' · revision ' + agent.agentRevision.toString(),
                    })),
                  ]}
                  onChange={(value) => {
                    select(value);
                    setLoaded(false);
                  }}
                />
              </Label>
              <Button type="button" disabled={!selected || loaded} onClick={() => setLoaded(true)}>
                Load current grant
              </Button>
            </div>
            {selected && loaded && (
              <GrantReader
                key={selection}
                tag={tag}
                scope={{ projectId: project, teamId, ...selected }}
                client={transport}
                delegations={delegations}
                refuse={refuse}
                onGrantInvalidated={onGrantInvalidated}
              />
            )}
          </>
        )}
      </div>
    </Card>
  );
}

type ReaderProps = {
  tag: string;
  scope: RoleGrantRef;
  client: RoleGrantClient;
  delegations?: DelegationClient;
  refuse: (code: Code) => void;
  onGrantInvalidated?: () => void;
};

function GrantReader({ tag, scope, client, delegations, refuse, onGrantInvalidated }: ReaderProps) {
  const queries = useQueryClient();
  const [revoked, setRevoked] = useState<bigint>();
  const [conflict, setConflict] = useState(false);
  const query = useQuery({
    queryKey: grantKey(tag, scope.projectId, scope.teamId, scope.agentId, scope.agentRevision),
    queryFn: ({ signal }) => client.getRoleGrant({ ...scope, signal }),
    retry: false,
    gcTime: 0,
    networkMode: 'always',
    refetchOnWindowFocus: false,
    enabled: revoked === undefined,
  });
  useEffect(() => {
    if (query.isFetching) resetOverlap(queries, 'assignment', tag, scope);
  }, [query.isFetching, queries, tag, scope.projectId, scope.teamId, scope.agentId, scope.agentRevision]);
  const code = query.error && ConnectError.from(query.error).code;
  useEffect(() => {
    if (code === Code.Unauthenticated || code === Code.PermissionDenied) refuse(code);
  }, [code, refuse]);
  const current = query.data;
  const expired = useGrantExpired(current?.expiresAtMs);
  if (revoked !== undefined) return <p role="status">Revoked grant revision {revoked.toString()}.</p>;
  if (query.isFetching) return <p role="status">Loading role grant…</p>;
  const refresh = (changed: boolean) => {
    setConflict(changed);
    void query.refetch();
  };
  if (code || !current)
    return (
      <>
        <p role="alert">{grantFailure(code || Code.Unavailable)}</p>
        <Button type="button" onClick={() => refresh(false)}>
          Refresh grant
        </Button>
      </>
    );
  if (expired) {
    return (
      <>
        <p role="status">Observed grant expired. Refresh to check for renewal.</p>
        <Button type="button" onClick={() => refresh(false)}>
          Refresh grant
        </Button>
      </>
    );
  }
  return (
    <>
      {conflict && <p role="alert">This role grant changed. Review the current grant before trying again.</p>}
      <GrantEditor
        key={current.revision.toString()}
        tag={tag}
        current={current}
        client={client}
        delegations={delegations}
        scope={scope}
        refresh={refresh}
        refuse={refuse}
        revoked={setRevoked}
        onGrantInvalidated={onGrantInvalidated}
      />
    </>
  );
}

type EditorProps = ReaderProps & {
  current: RoleGrantRead;
  refresh: (changed: boolean) => void;
  revoked: (revision: bigint) => void;
};

function GrantEditor({
  tag,
  current,
  client,
  delegations,
  scope,
  refresh,
  refuse,
  revoked,
  onGrantInvalidated,
}: EditorProps) {
  const queries = useQueryClient();
  const [roles, setRoles] = useState(current.roles);
  const [capabilities, setCapabilities] = useState(current.capabilities);
  const [capacity, setCapacity] = useState(current.claimCapacity.toString());
  const [action, setAction] = useState<'reduce' | 'revoke'>();
  const parsed = /^\d{1,20}$/.test(capacity) ? BigInt(capacity) : undefined;
  const canReduce =
    roles.length > 0 &&
    parsed !== undefined &&
    parsed <= current.claimCapacity &&
    (roles.length < current.roles.length ||
      capabilities.length < current.capabilities.length ||
      parsed < current.claimCapacity);
  const command = useTeamMutation({
    // A revised grant also affects the other panel if this editor was closed mid-request.
    onSettled: () => {
      resetOverlap(queries, 'assignment', tag, scope);
    },
    onSuccess: onGrantInvalidated,
    mutationFn: async (operation: 'reduce' | 'revoke') => {
      if (grantExpired(current.expiresAtMs, Date.now())) {
        throw new ConnectError('Role grant expired.', Code.FailedPrecondition);
      }
      const input = { ...scope, expectedRevision: current.revision };
      if (operation === 'revoke') return client.revokeRoleGrant(input);
      if (!canReduce || parsed === undefined) throw new ConnectError('Invalid reduction.', Code.InvalidArgument);
      return client.reduceRoleGrant({
        ...input,
        roles,
        capabilities,
        claimCapacity: parsed,
        expiresAtMs: current.expiresAtMs,
      });
    },
  });
  function begin(operation: 'reduce' | 'revoke') {
    command.reset();
    onGrantInvalidated?.();
    setAction(operation);
  }
  function confirm() {
    if (!action || command.isPending) return;
    if (grantExpired(current.expiresAtMs, Date.now())) {
      setAction(undefined);
      refresh(false);
      return;
    }
    command.mutate(action, {
      onSuccess: (result, operation) => {
        setAction(undefined);
        if (operation === 'revoke') revoked(result.revision);
        else refresh(false);
      },
      onError: (error) => {
        const code = ConnectError.from(error).code;
        if (code === Code.PermissionDenied || code === Code.Unauthenticated) refuse(code);
        else if (code === Code.Aborted || code === Code.FailedPrecondition) {
          setAction(undefined);
          onGrantInvalidated?.();
          refresh(true);
        }
      },
    });
  }
  const revoking = action === 'revoke';
  return (
    <>
      <section aria-label="Current role grant" className="bg-muted/40 grid gap-2 rounded-md border p-3">
        <div className="flex flex-wrap items-center gap-2">
          <span className="text-sm font-medium">Current grant</span>
          <bdi className="font-mono text-xs wrap-anywhere">{current.agentId}</bdi>
          <Badge variant="outline">Revision {current.revision.toString()}</Badge>
          <Button type="button" variant="outline" size="sm" disabled={command.isPending} onClick={() => refresh(false)}>
            <RefreshCwIcon aria-hidden /> Refresh grant
          </Button>
        </div>
        <p className="text-muted-foreground text-xs">
          Expires {formatExpiry(current.expiresAtMs)}. Claim capacity {current.claimCapacity.toString()}.
        </p>
        <ReservationObservation capacity={current.claimCapacity} reservations={current.reservations} />
        <TeamLimitsObservation grant={current} />
        {delegations && (
          <DelegationOverlapBesideAssignment
            tag={tag}
            scope={scope}
            assignment={current}
            client={delegations}
            onUnauthenticated={() => refuse(Code.Unauthenticated)}
          />
        )}
      </section>
      <div className="grid gap-3 sm:grid-cols-2">
        <GrantedList label="Roles" values={roles} change={setRoles} />
        <GrantedList label="Capabilities" values={capabilities} change={setCapabilities} />
      </div>
      <Label className="grid max-w-xs gap-2">
        Claim capacity
        <Input
          inputMode="numeric"
          value={capacity}
          maxLength={20}
          aria-invalid={parsed === undefined || parsed > current.claimCapacity}
          onChange={(e) => setCapacity(e.target.value)}
        />
      </Label>
      <div className="flex flex-wrap items-center gap-3">
        <Button type="button" disabled={!canReduce || command.isPending} onClick={() => begin('reduce')}>
          Review reduction
        </Button>
        <Button type="button" variant="destructive" disabled={command.isPending} onClick={() => begin('revoke')}>
          Revoke grant
        </Button>
      </div>
      {action && (
        <Dialog
          open
          onOpenChange={(open) => {
            if (!open && !command.isPending) setAction(undefined);
          }}
        >
          <DialogContent className="max-h-[90dvh] overflow-y-auto sm:max-w-lg" showCloseButton={!command.isPending}>
            <DialogHeader>
              <DialogTitle>{revoking ? 'Revoke role grant?' : 'Reduce role grant?'}</DialogTitle>
              <DialogDescription>
                {scope.agentId} · Agent revision {scope.agentRevision.toString()} · Grant revision{' '}
                {current.revision.toString()}
              </DialogDescription>
            </DialogHeader>
            {revoking ? (
              <p>
                Revoke removes every role and capability for this Agent revision. The Agent may lose access to active
                claims.
              </p>
            ) : (
              <>
                <p>
                  The Agent keeps {roles.join(', ')} with{' '}
                  {capabilities.length ? 'capabilities ' + capabilities.join(', ') : 'no capabilities'} and claim
                  capacity {capacity}. Expiry stays {formatExpiry(current.expiresAtMs)}.
                </p>
                {current.reservations && parsed !== undefined && (
                  <ReductionReservationWarning proposedCapacity={parsed} reservations={current.reservations} />
                )}
              </>
            )}
            {command.error && <p role="alert">{grantFailure(ConnectError.from(command.error).code)}</p>}
            <DialogFooter>
              <Button type="button" variant="outline" disabled={command.isPending} onClick={() => setAction(undefined)}>
                Cancel
              </Button>
              <Button
                type="button"
                variant={revoking ? 'destructive' : 'default'}
                disabled={command.isPending}
                onClick={confirm}
              >
                {revoking ? 'Confirm revoke' : 'Confirm reduce'}
              </Button>
            </DialogFooter>
          </DialogContent>
        </Dialog>
      )}
    </>
  );
}

function GrantedList({
  label,
  values,
  change,
}: {
  label: 'Roles' | 'Capabilities';
  values: string[];
  change: (values: string[]) => void;
}) {
  return (
    <div className="grid content-start gap-2">
      <span className="text-sm font-medium">{label}</span>
      {values.length ? (
        <ul aria-label={label} className="flex flex-wrap gap-2">
          {values.map((value) => (
            <li key={value}>
              <Button
                type="button"
                variant="secondary"
                size="sm"
                onClick={() => change(values.filter((item) => item !== value))}
              >
                Remove {value}
              </Button>
            </li>
          ))}
        </ul>
      ) : (
        <p role="status">
          {label === 'Roles' ? 'No roles remain. Keep one role or revoke the grant.' : 'No capabilities remain.'}
        </p>
      )}
    </div>
  );
}
