import { Code, ConnectError } from '@connectrpc/connect';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { ShieldIcon, RefreshCwIcon } from 'lucide-react';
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
import {
  delegationClient,
  type DelegationBound,
  type DelegationClient,
  type DelegationRead,
  type DelegationRef,
} from './delegation-client';
import { delegationFailure, formatExpiry, grantExpired as boundExpired, useGrantExpired } from './delegation-display';
import { AssignmentOverlapBesideDelegation, resetOverlap } from './effective-grant-overlap';
import { roleGrantClient, type RoleGrantClient } from './role-grant-client';
import { useTeamMutation } from './use-team-mutation';

type AgentChoice = {
  agentId: string;
  agentRevision: bigint;
};

function delegationKey(tag: string, project: string, teamId: string, agentId: string, agentRevision: bigint) {
  return ['team-delegation', tag, project, teamId, agentId, agentRevision.toString()] as const;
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
  onDelegationInvalidated?: () => void;
  client?: DelegationClient;
  roleGrants?: RoleGrantClient;
};

export function DelegationPanel(props: PanelProps) {
  return <DelegationView key={JSON.stringify([props.tag, props.project, props.teamId])} {...props} />;
}

function DelegationView({
  project,
  teamId,
  tag,
  agents,
  onUnauthenticated,
  onDelegationInvalidated,
  client,
  roleGrants,
}: PanelProps) {
  const transport = useMemo(() => client ?? delegationClient(tag), [client, tag]);
  const assignments = useMemo(() => roleGrants ?? roleGrantClient(tag), [roleGrants, tag]);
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
        onDelegationInvalidated?.();
      }
      if (code === Code.Unauthenticated) onUnauthenticated();
    },
    [onDelegationInvalidated, onUnauthenticated],
  );
  if (denied === Code.Unauthenticated) return null;
  return (
    <Card>
      <CardHeader>
        <CardTitle className="flex items-center gap-2">
          <ShieldIcon aria-hidden className="text-primary-ink size-4" />
          Operator delegation
        </CardTitle>
      </CardHeader>
      <div className="grid gap-4 p-4">
        {denied ? (
          <p role="alert">{delegationFailure(denied)}</p>
        ) : !choices.length ? (
          <p role="status">No current Agent revisions are listed for this team.</p>
        ) : (
          <>
            <div className="flex flex-wrap items-end gap-3">
              <Label className="grid gap-2">
                Delegation target
                <NativeSelect
                  label="Delegation target"
                  value={selected ? selection : ''}
                  options={[
                    { value: '', label: 'Select an Agent revision' },
                    ...choices.map((agent) => ({
                      value: choiceKey(agent),
                      label: agent.agentId + ' · Agent revision ' + agent.agentRevision.toString(),
                    })),
                  ]}
                  onChange={(value) => {
                    select(value);
                    setLoaded(false);
                  }}
                />
              </Label>
              <Button type="button" disabled={!selected || loaded} onClick={() => setLoaded(true)}>
                Load delegation
              </Button>
            </div>
            {selected && loaded && (
              <DelegationReader
                key={selection}
                tag={tag}
                scope={{ projectId: project, teamId, ...selected }}
                client={transport}
                roleGrants={assignments}
                refuse={refuse}
                onDelegationInvalidated={onDelegationInvalidated}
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
  scope: DelegationRef;
  client: DelegationClient;
  roleGrants: RoleGrantClient;
  refuse: (code: Code) => void;
  onDelegationInvalidated?: () => void;
};

function DelegationReader({ tag, scope, client, roleGrants, refuse, onDelegationInvalidated }: ReaderProps) {
  const queries = useQueryClient();
  const [revoked, setRevoked] = useState<bigint>();
  const [conflict, setConflict] = useState(false);
  const query = useQuery({
    queryKey: delegationKey(tag, scope.projectId, scope.teamId, scope.agentId, scope.agentRevision),
    queryFn: ({ signal }) => client.getDelegation({ ...scope, signal }),
    retry: false,
    gcTime: 0,
    networkMode: 'always',
    refetchOnWindowFocus: false,
    enabled: revoked === undefined,
  });
  useEffect(() => {
    if (query.isFetching) resetOverlap(queries, 'delegation', tag, scope);
  }, [query.isFetching, queries, tag, scope.projectId, scope.teamId, scope.agentId, scope.agentRevision]);
  const code = query.error && ConnectError.from(query.error).code;
  useEffect(() => {
    if (code === Code.Unauthenticated || code === Code.PermissionDenied) refuse(code);
  }, [code, refuse]);
  const current = query.data;
  const ceilingClockExpired = useGrantExpired(current?.ceiling?.expiresAtMs);
  const grantClockExpired = useGrantExpired(current?.grant?.expiresAtMs);
  if (revoked !== undefined) {
    return (
      <>
        <p role="status">Revoked delegation at policy revision {revoked.toString()}.</p>
        <Button type="button" onClick={() => setRevoked(undefined)}>
          Refresh delegation
        </Button>
      </>
    );
  }
  if (query.isFetching) return <p role="status">Loading operator delegation…</p>;
  const refresh = (changed: boolean) => {
    setConflict(changed);
    void query.refetch();
  };
  if (code || !current)
    return (
      <>
        <p role="alert">{delegationFailure(code || Code.Unavailable)}</p>
        <Button type="button" onClick={() => refresh(false)}>
          Refresh delegation
        </Button>
      </>
    );
  if (current.closed) {
    return (
      <>
        <p role="status">
          The independent ceiling for this Agent revision is closed at policy revision{' '}
          {current.policyRevision.toString()}. Operator grants cannot be changed here.
        </p>
        <Button type="button" onClick={() => refresh(false)}>
          Refresh delegation
        </Button>
      </>
    );
  }
  if (!current.ceiling) {
    return (
      <>
        <p role="status">No independent ceiling is published for this Agent revision.</p>
        <Button type="button" onClick={() => refresh(false)}>
          Refresh delegation
        </Button>
      </>
    );
  }
  const ceilingExpiredAtObservation = current.observedAtMs >= current.ceiling.expiresAtMs;
  const grantExpiredAtObservation = Boolean(current.grant && current.observedAtMs >= current.grant.expiresAtMs);
  const ceilingIsExpired = ceilingExpiredAtObservation || ceilingClockExpired;
  const grantIsExpired = Boolean(current.grant && (grantExpiredAtObservation || grantClockExpired));
  // An expired ceiling with no stored grant has nothing left to manage here.
  if (ceilingIsExpired && !current.grant) {
    return (
      <>
        <p role="status">The ceiling has expired for this Agent revision.</p>
        <Button type="button" onClick={() => refresh(false)}>
          Refresh delegation
        </Button>
      </>
    );
  }
  return (
    <>
      {conflict && <p role="alert">This delegation policy changed. Review the current view before trying again.</p>}
      <DelegationEditor
        key={[current.policyRevision.toString(), current.grant?.expiresAtMs.toString() ?? 'none'].join(':')}
        tag={tag}
        current={{ ...current, ceiling: current.ceiling }}
        ceilingIsExpired={ceilingIsExpired}
        grantIsExpired={grantIsExpired}
        client={client}
        roleGrants={roleGrants}
        scope={scope}
        refresh={refresh}
        refuse={refuse}
        revoked={setRevoked}
        onDelegationInvalidated={onDelegationInvalidated}
      />
    </>
  );
}

type EditorProps = ReaderProps & {
  current: DelegationRead & { ceiling: DelegationBound };
  ceilingIsExpired: boolean;
  grantIsExpired: boolean;
  refresh: (changed: boolean) => void;
  revoked: (revision: bigint) => void;
};

function DelegationEditor({
  tag,
  current,
  ceilingIsExpired,
  grantIsExpired,
  client,
  roleGrants,
  scope,
  refresh,
  refuse,
  revoked,
  onDelegationInvalidated,
}: EditorProps) {
  const queries = useQueryClient();
  const ceiling = current.ceiling;
  const storedGrant = current.grant;
  const liveGrant = storedGrant && !grantIsExpired ? storedGrant : undefined;
  const [roles, setRoles] = useState(liveGrant?.roles ?? []);
  const [capabilities, setCapabilities] = useState(liveGrant?.capabilities ?? []);
  const [capacity, setCapacity] = useState((liveGrant?.claimCapacity ?? 0n).toString());
  const [expiresAt, setExpiresAt] = useState((liveGrant?.expiresAtMs ?? ceiling.expiresAtMs).toString());
  const [action, setAction] = useState<'grant' | 'reduce' | 'revoke'>();
  useEffect(() => {
    if (action === 'reduce' && !liveGrant) setAction(undefined);
    if (action === 'grant' && storedGrant) setAction(undefined);
    if (action === 'revoke' && !storedGrant) setAction(undefined);
  }, [action, liveGrant, storedGrant]);
  const parsedCapacity = /^\d{1,20}$/.test(capacity) ? BigInt(capacity) : undefined;
  const parsedExpiry = /^\d{1,20}$/.test(expiresAt) ? BigInt(expiresAt) : undefined;
  const canMutateTerms = current.canModifyGrant && !ceilingIsExpired;
  const withinCeiling =
    parsedCapacity !== undefined &&
    parsedExpiry !== undefined &&
    isSubset(roles, ceiling.roles) &&
    isSubset(capabilities, ceiling.capabilities) &&
    parsedCapacity <= ceiling.claimCapacity &&
    parsedExpiry <= ceiling.expiresAtMs &&
    parsedExpiry > current.observedAtMs &&
    parsedExpiry > BigInt(Date.now());
  // Decider refuses a new grant while any stored grant remains, including expired ones.
  const canGrant = canMutateTerms && !storedGrant && roles.length > 0 && withinCeiling && current.policyRevision > 0n;
  const canReduce =
    canMutateTerms &&
    liveGrant !== undefined &&
    roles.length > 0 &&
    withinCeiling &&
    parsedCapacity !== undefined &&
    parsedExpiry !== undefined &&
    isSubset(roles, liveGrant.roles) &&
    isSubset(capabilities, liveGrant.capabilities) &&
    parsedCapacity <= liveGrant.claimCapacity &&
    parsedExpiry <= liveGrant.expiresAtMs &&
    (roles.length < liveGrant.roles.length ||
      capabilities.length < liveGrant.capabilities.length ||
      parsedCapacity < liveGrant.claimCapacity ||
      parsedExpiry < liveGrant.expiresAtMs);
  // Host-derived can_modify_grant covers the original operator; revoke stays available for expired grants.
  const canRevoke = current.canModifyGrant && storedGrant !== undefined;
  const command = useTeamMutation({
    // A revised grant also affects the other panel if this editor was closed mid-request.
    onSettled: () => {
      resetOverlap(queries, 'delegation', tag, scope);
    },
    onSuccess: onDelegationInvalidated,
    mutationFn: async (operation: 'grant' | 'reduce' | 'revoke') => {
      const input = { ...scope, expectedRevision: current.policyRevision };
      if (operation === 'revoke') {
        if (!canRevoke) throw new ConnectError('Invalid revoke.', Code.InvalidArgument);
        return client.revokeDelegation(input);
      }
      if (boundExpired(ceiling.expiresAtMs, Date.now()) || current.observedAtMs >= ceiling.expiresAtMs) {
        throw new ConnectError('Delegation ceiling expired.', Code.FailedPrecondition);
      }
      if (parsedCapacity === undefined || parsedExpiry === undefined || parsedExpiry <= BigInt(Date.now())) {
        throw new ConnectError('Invalid delegation terms.', Code.InvalidArgument);
      }
      const terms = {
        ...input,
        roles,
        capabilities,
        claimCapacity: parsedCapacity,
        expiresAtMs: parsedExpiry,
      };
      if (operation === 'grant') {
        if (!canGrant) throw new ConnectError('Invalid grant.', Code.InvalidArgument);
        return client.grantDelegation(terms);
      }
      if (!canReduce) throw new ConnectError('Invalid reduction.', Code.InvalidArgument);
      return client.reduceDelegation(terms);
    },
  });
  function begin(operation: 'grant' | 'reduce' | 'revoke') {
    command.reset();
    onDelegationInvalidated?.();
    setAction(operation);
  }
  function confirm() {
    if (!action || command.isPending) return;
    if (action !== 'revoke') {
      if (
        boundExpired(ceiling.expiresAtMs, Date.now()) ||
        current.observedAtMs >= ceiling.expiresAtMs ||
        (liveGrant &&
          (boundExpired(liveGrant.expiresAtMs, Date.now()) || current.observedAtMs >= liveGrant.expiresAtMs))
      ) {
        setAction(undefined);
        refresh(false);
        return;
      }
    }
    command.mutate(action, {
      onSuccess: (result, operation) => {
        setAction(undefined);
        if (operation === 'revoke') revoked(result.policyRevision);
        else refresh(false);
      },
      onError: (error) => {
        const code = ConnectError.from(error).code;
        if (code === Code.PermissionDenied || code === Code.Unauthenticated) refuse(code);
        else if (code === Code.Aborted || code === Code.FailedPrecondition) {
          setAction(undefined);
          onDelegationInvalidated?.();
          refresh(true);
        }
      },
    });
  }
  const limit = liveGrant ?? ceiling;
  return (
    <>
      <section aria-label="Current operator delegation" className="bg-muted/40 grid gap-3 rounded-md border p-3">
        <div className="flex flex-wrap items-center gap-2">
          <span className="text-sm font-medium">Current delegation</span>
          <bdi className="font-mono text-xs wrap-anywhere">{scope.agentId}</bdi>
          <Badge variant="outline">Policy revision {current.policyRevision.toString()}</Badge>
          <Button type="button" variant="outline" size="sm" disabled={command.isPending} onClick={() => refresh(false)}>
            <RefreshCwIcon aria-hidden /> Refresh delegation
          </Button>
        </div>
        <BoundObservation label="Ceiling" bound={ceiling} />
        {liveGrant ? (
          <BoundObservation label="Operator grant" bound={liveGrant} />
        ) : storedGrant && grantIsExpired ? (
          <>
            <BoundObservation label="Expired operator grant" bound={storedGrant} />
            <p role="status">The operator grant has expired. Revoke it before granting again.</p>
          </>
        ) : (
          <p role="status">No stored operator grant. Grant within the ceiling when permitted.</p>
        )}
        {liveGrant && (
          <AssignmentOverlapBesideDelegation
            tag={tag}
            scope={scope}
            operatorGrant={liveGrant}
            observedAtMs={current.observedAtMs}
            client={roleGrants}
            onUnauthenticated={() => refuse(Code.Unauthenticated)}
          />
        )}
        {ceilingIsExpired && <p role="status">The ceiling has expired for this Agent revision.</p>}
        {!current.canModifyGrant && (
          <p role="status">This signed session cannot grant, reduce, or revoke operator delegation.</p>
        )}
      </section>
      {canMutateTerms && (!storedGrant || liveGrant) && (
        <>
          <CeilingPicker label="Roles" options={limit.roles} values={roles} change={setRoles} />
          <CeilingPicker
            label="Capabilities"
            options={limit.capabilities}
            values={capabilities}
            change={setCapabilities}
          />
          <div className="grid gap-3 sm:grid-cols-2">
            <Label className="grid max-w-xs gap-2">
              Claim capacity
              <Input
                inputMode="numeric"
                value={capacity}
                maxLength={20}
                aria-invalid={parsedCapacity === undefined || parsedCapacity > limit.claimCapacity}
                onChange={(e) => setCapacity(e.target.value)}
              />
            </Label>
            <Label className="grid max-w-xs gap-2">
              Expires at (ms UTC)
              <Input
                inputMode="numeric"
                value={expiresAt}
                maxLength={20}
                aria-invalid={
                  parsedExpiry === undefined || parsedExpiry > limit.expiresAtMs || parsedExpiry <= current.observedAtMs
                }
                onChange={(e) => setExpiresAt(e.target.value)}
              />
            </Label>
          </div>
          <div className="flex flex-wrap items-center gap-3">
            <Button
              type="button"
              disabled={!(liveGrant ? canReduce : canGrant) || command.isPending}
              onClick={() => begin(liveGrant ? 'reduce' : 'grant')}
            >
              {liveGrant ? 'Review reduction' : 'Review grant'}
            </Button>
          </div>
        </>
      )}
      {canRevoke && (
        <div className="flex flex-wrap items-center gap-3">
          <Button type="button" variant="destructive" disabled={command.isPending} onClick={() => begin('revoke')}>
            Revoke grant
          </Button>
        </div>
      )}
      {action && (
        <Dialog
          open
          onOpenChange={(open) => {
            if (!open && !command.isPending) setAction(undefined);
          }}
        >
          <DialogContent className="max-h-[90dvh] overflow-y-auto sm:max-w-lg" showCloseButton={!command.isPending}>
            <DialogHeader>
              <DialogTitle>
                {action === 'revoke'
                  ? 'Revoke operator grant?'
                  : action === 'grant'
                    ? 'Grant operator roles?'
                    : 'Reduce operator grant?'}
              </DialogTitle>
              <DialogDescription>
                {scope.agentId} · Agent revision {scope.agentRevision.toString()} · Policy revision{' '}
                {current.policyRevision.toString()}
              </DialogDescription>
            </DialogHeader>
            {action === 'revoke' ? (
              <p>
                This removes the operator grant for this Agent revision. The independent ceiling and the underlying role
                assignment stay in place.
              </p>
            ) : (
              <p>
                The delegation allows {roles.join(', ')} with{' '}
                {capabilities.length ? 'capabilities ' + capabilities.join(', ') : 'no capabilities'}, claim capacity{' '}
                {capacity}, and expiry {parsedExpiry !== undefined ? formatExpiry(parsedExpiry) : expiresAt}.
              </p>
            )}
            {command.error && <p role="alert">{delegationFailure(ConnectError.from(command.error).code)}</p>}
            <DialogFooter>
              <Button type="button" variant="outline" disabled={command.isPending} onClick={() => setAction(undefined)}>
                Cancel
              </Button>
              <Button
                type="button"
                variant={action === 'revoke' ? 'destructive' : 'default'}
                disabled={command.isPending}
                onClick={confirm}
              >
                {action === 'revoke' ? 'Confirm revoke' : action === 'grant' ? 'Confirm grant' : 'Confirm reduce'}
              </Button>
            </DialogFooter>
          </DialogContent>
        </Dialog>
      )}
    </>
  );
}

function isSubset(left: readonly string[], right: readonly string[]): boolean {
  const allowed = new Set(right);
  return left.every((value) => allowed.has(value));
}

function BoundObservation({ label, bound }: { label: string; bound: DelegationBound }) {
  return (
    <div className="grid gap-1" aria-label={label}>
      <span className="text-sm font-medium">{label}</span>
      <p className="text-muted-foreground text-xs">
        Roles {bound.roles.join(', ') || 'none'}. Capabilities {bound.capabilities.join(', ') || 'none'}. Claim capacity{' '}
        {bound.claimCapacity.toString()}. Expires {formatExpiry(bound.expiresAtMs)}.
      </p>
    </div>
  );
}

function CeilingPicker({
  label,
  options,
  values,
  change,
}: {
  label: 'Roles' | 'Capabilities';
  options: readonly string[];
  values: string[];
  change: (values: string[]) => void;
}) {
  return (
    <div className="grid content-start gap-2">
      <span className="text-sm font-medium">{label}</span>
      {options.length ? (
        <ul aria-label={label} className="flex flex-wrap gap-2">
          {options.map((value) => {
            const selected = values.includes(value);
            return (
              <li key={value}>
                <Button
                  type="button"
                  variant={selected ? 'secondary' : 'outline'}
                  size="sm"
                  onClick={() => change(selected ? values.filter((item) => item !== value) : [...values, value].sort())}
                >
                  {selected ? 'Remove ' : 'Add '}
                  {value}
                </Button>
              </li>
            );
          })}
        </ul>
      ) : (
        <p role="status">
          {label === 'Roles' ? 'No roles remain in the ceiling.' : 'No capabilities remain in the ceiling.'}
        </p>
      )}
      {label === 'Roles' && values.length === 0 && (
        <p role="status">Keep at least one role to grant or reduce, or revoke the grant.</p>
      )}
    </div>
  );
}
