import { Code, ConnectError } from '@connectrpc/connect';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { GitForkIcon, RefreshCwIcon } from 'lucide-react';
import { useContext, useEffect, useMemo, useState } from 'react';

import { ConsoleSessionTag } from '@/components/console-session';
import { NativeSelect, RadioCards } from '@/components/field';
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
import { Label } from '@/components/ui/label';

import type { HandoffEntry } from './activity-client';
import { DirectRouteTopology } from './direct-route-topology';
import {
  directRoutesClient,
  type DirectRoutes,
  type DirectRoutesClient,
  type DirectRoutesMode,
} from './direct-routes-client';
import { MemberFlowDetail } from './member-flow-detail';
import { MemberRouteInspector } from './member-route-inspector';
import { useTeamMutation } from './use-team-mutation';

function routesKey(tag: string, project: string, teamId: string) {
  return ['team-direct-routes', tag, project, teamId] as const;
}

function failure(code: Code) {
  switch (code) {
    case Code.PermissionDenied:
      return 'You do not have access to direct message routing for this team.';
    case Code.NotFound:
      return 'No team found. Check the project and team IDs.';
    case Code.InvalidArgument:
      return 'Check the routing mode and supervisor Agent ID.';
    case Code.FailedPrecondition:
    case Code.Aborted:
      return 'Direct routes changed. Review the latest settings before trying again.';
    case Code.DataLoss:
      return 'The direct routes response could not be verified.';
    default:
      return 'Direct message routing is unavailable. Try again.';
  }
}

function modeLabel(mode: DirectRoutesMode) {
  return mode === 'mesh' ? 'Mesh' : 'Supervisor';
}

function consequences(mode: DirectRoutesMode, supervisorAgentId: string) {
  if (mode === 'mesh') {
    return 'Teammates in the same collaboration can exchange private messages and discover each other. Shared channels and work stay unchanged.';
  }
  return `Workers can discover and message ${supervisorAgentId || 'the supervisor'} within their collaboration. Worker-to-worker private communication is blocked. Queued messages can delay later deliveries until an administrator cancels them or restores access. Shared channels and work stay unchanged.`;
}

function draftEquals(current: DirectRoutes, mode: DirectRoutesMode, supervisorAgentId: string) {
  if (current.mode !== mode) return false;
  return mode === 'mesh' ? true : current.supervisorAgentId === supervisorAgentId;
}

type DirectRoutesPanelProps = {
  activity?: { entries: readonly HandoffEntry[]; onSelect: (handoffId: string) => void };
  project: string;
  teamId: string;
  memberIds: readonly string[];
  onUnauthenticated: () => void;
  client?: DirectRoutesClient;
  tag?: string;
};

export function DirectRoutesPanel(props: DirectRoutesPanelProps) {
  return <DirectRoutesView key={JSON.stringify([props.project, props.teamId])} {...props} />;
}

function DirectRoutesView({
  project,
  teamId,
  memberIds,
  onUnauthenticated,
  client: injected,
  tag: tagProp,
  activity,
}: DirectRoutesPanelProps) {
  const sessionTag = useContext(ConsoleSessionTag);
  const tag = tagProp ?? sessionTag ?? 'current';
  const queries = useQueryClient();
  const transport = useMemo(() => injected ?? directRoutesClient(tag), [injected, tag]);
  const key = useMemo(() => routesKey(tag, project, teamId), [tag, project, teamId]);
  const members = useMemo(() => [...new Set(memberIds.filter((id) => id.trim().length > 0))], [memberIds]);
  const [expired, setExpired] = useState(false);
  const [denied, setDenied] = useState(false);
  const [draftMode, setDraftMode] = useState<DirectRoutesMode>('mesh');
  const [draftSupervisor, setDraftSupervisor] = useState('');
  const [pending, setPending] = useState<{
    requestId: string;
    expectedRevision: bigint;
    mode: DirectRoutesMode;
    supervisorAgentId: string;
  }>();

  const query = useQuery({
    queryKey: key,
    queryFn: ({ signal }) => transport.getDirectRoutes(project, teamId, signal),
    enabled: !expired && !denied,
    retry: false,
    refetchOnWindowFocus: true,
    gcTime: 0,
    networkMode: 'always',
  });

  const current = !expired && !denied && !query.error ? query.data : undefined;

  useEffect(() => {
    if (!current) return;
    setDraftMode(current.mode);
    setDraftSupervisor(
      current.mode === 'supervisor' && members.includes(current.supervisorAgentId)
        ? current.supervisorAgentId
        : (members[0] ?? ''),
    );
  }, [current, members]);

  useEffect(() => {
    setDraftSupervisor((value) => (value && members.includes(value) ? value : (members[0] ?? '')));
  }, [members]);

  useEffect(() => {
    return () => {
      queries.removeQueries({ queryKey: key });
    };
  }, [queries, key]);

  const queryFailure = query.error ?? query.failureReason;
  const authError = denied
    ? Code.PermissionDenied
    : queryFailure && ConnectError.from(queryFailure).code === Code.Unauthenticated
      ? Code.Unauthenticated
      : queryFailure && ConnectError.from(queryFailure).code === Code.PermissionDenied
        ? Code.PermissionDenied
        : undefined;

  useEffect(() => {
    if (authError === Code.Unauthenticated) {
      setExpired(true);
      setPending(undefined);
      queries.removeQueries({ queryKey: key });
      onUnauthenticated();
      return;
    }
    if (authError === Code.PermissionDenied && queryFailure) {
      setDenied(true);
      setPending(undefined);
      queries.removeQueries({ queryKey: key });
    }
  }, [authError, onUnauthenticated, queryFailure, queries, key]);

  const onAuthFailure = (code: Code) => {
    if (code === Code.Unauthenticated) {
      setExpired(true);
      setPending(undefined);
      queries.removeQueries({ queryKey: key });
      onUnauthenticated();
      return true;
    }
    if (code === Code.PermissionDenied) {
      setDenied(true);
      setPending(undefined);
      queries.removeQueries({ queryKey: key });
      return true;
    }
    return false;
  };

  const save = useTeamMutation({
    mutationFn: (input: {
      requestId: string;
      expectedRevision: bigint;
      mode: DirectRoutesMode;
      supervisorAgentId: string;
    }) =>
      transport.setDirectRoutes({
        projectId: project,
        teamId,
        expectedRevision: input.expectedRevision,
        requestId: input.requestId,
        mode: input.mode,
        supervisorAgentId: input.supervisorAgentId,
      }),
    onError: (error) => {
      const code = ConnectError.from(error).code;
      if (onAuthFailure(code)) return;
      if (code === Code.FailedPrecondition || code === Code.Aborted) {
        setPending(undefined);
        void queries.invalidateQueries({ queryKey: key });
      }
    },
    onSuccess: async (next) => {
      await queries.cancelQueries({ queryKey: key });
      setPending(undefined);
      queries.setQueryData(key, next);
      setDraftMode(next.mode);
      setDraftSupervisor(
        next.mode === 'supervisor' && members.includes(next.supervisorAgentId)
          ? next.supervisorAgentId
          : (members[0] ?? ''),
      );
    },
  });

  if (expired || authError === Code.Unauthenticated) return null;

  const selectedSupervisor = draftMode === 'supervisor' ? draftSupervisor : '';
  const dirty = current ? !draftEquals(current, draftMode, selectedSupervisor) : false;
  const canPropose =
    !!current && dirty && (draftMode === 'mesh' || (selectedSupervisor !== '' && members.includes(selectedSupervisor)));
  const loadError = denied
    ? Code.PermissionDenied
    : queryFailure && ConnectError.from(queryFailure).code !== Code.Unauthenticated
      ? ConnectError.from(queryFailure).code
      : undefined;

  return (
    <Card>
      <CardHeader className="flex-wrap">
        <CardTitle className="flex items-center gap-2">
          <GitForkIcon aria-hidden className="text-primary-ink size-4" />
          Direct message routes
          {current && <Badge variant="secondary">Revision {current.revision.toString()}</Badge>}
        </CardTitle>
        <Button
          type="button"
          size="sm"
          variant="outline"
          disabled={query.isFetching || denied}
          onClick={() => {
            save.reset();
            setPending(undefined);
            void query.refetch();
          }}
        >
          <RefreshCwIcon aria-hidden /> Refresh routes
        </Button>
      </CardHeader>

      <div aria-live="polite" className="grid gap-4 p-4">
        {denied || loadError === Code.PermissionDenied ? (
          <p role="alert" className="text-danger-ink">
            {failure(Code.PermissionDenied)}
          </p>
        ) : query.isPending && !current ? (
          <p role="status">Loading direct message routes…</p>
        ) : loadError ? (
          <p role="alert" className="text-danger-ink">
            {failure(loadError)}
          </p>
        ) : current ? (
          <>
            <section
              role="region"
              aria-label="Current direct routes"
              className="bg-muted/40 grid gap-2 rounded-md border p-3"
            >
              <div className="flex flex-wrap items-center gap-2">
                <span className="text-sm font-medium">Current routing</span>
                <Badge variant="outline">{modeLabel(current.mode)}</Badge>
                {current.mode === 'supervisor' && (
                  <bdi className="font-mono text-xs wrap-anywhere">{current.supervisorAgentId}</bdi>
                )}
              </div>
              <p className="text-muted-foreground text-xs">{consequences(current.mode, current.supervisorAgentId)}</p>
              {current.mode === 'supervisor' && !members.includes(current.supervisorAgentId) && (
                <p role="status" className="text-danger-ink text-xs">
                  The authorized supervisor is not in the current Team membership. Pick a lead from the members below
                  before changing routes.
                </p>
              )}
              {!query.isFetching && !save.isPending && (
                <>
                  <MemberFlowDetail>
                    {(focus) =>
                      members.includes(focus) && (
                        <p className="text-xs wrap-anywhere">
                          Saved routes ·{' '}
                          {current.mode === 'mesh' ? (
                            'Mesh'
                          ) : !members.includes(current.supervisorAgentId) ? (
                            'Supervisor unavailable'
                          ) : current.supervisorAgentId === focus ? (
                            'Supervisor for this team'
                          ) : (
                            <>
                              Via <bdi className="font-mono">{current.supervisorAgentId}</bdi> only
                            </>
                          )}
                        </p>
                      )
                    }
                  </MemberFlowDetail>
                  <DirectRouteTopology
                    mode={current.mode}
                    supervisorAgentId={current.supervisorAgentId}
                    memberIds={members}
                  />
                  {activity && members.length > 1 && (
                    <MemberRouteInspector
                      key={current.revision.toString()}
                      routes={current}
                      memberIds={members}
                      entries={activity.entries}
                      onSelect={activity.onSelect}
                    />
                  )}
                </>
              )}
            </section>

            {!pending && save.error && (
              <p role="alert" className="text-danger-ink text-sm">
                {failure(ConnectError.from(save.error).code)}
              </p>
            )}

            <RadioCards
              name="direct-routes-mode"
              label="Proposed routing"
              columns={2}
              value={draftMode}
              onChange={(mode) => {
                save.reset();
                setPending(undefined);
                setDraftMode(mode);
                if (mode === 'supervisor' && !draftSupervisor) setDraftSupervisor(members[0] ?? '');
              }}
              options={[
                {
                  value: 'mesh',
                  label: 'Mesh',
                  description: consequences('mesh', ''),
                },
                {
                  value: 'supervisor',
                  label: 'Supervisor',
                  description: consequences('supervisor', draftSupervisor || 'the selected lead'),
                },
              ]}
            />

            {draftMode === 'supervisor' && (
              <Label className="grid gap-2 text-sm">
                Supervisor Agent
                {members.length ? (
                  <NativeSelect
                    label="Supervisor Agent"
                    value={draftSupervisor}
                    options={members.map((id) => ({ value: id, label: id }))}
                    onChange={(value) => {
                      save.reset();
                      setPending(undefined);
                      setDraftSupervisor(value);
                    }}
                  />
                ) : (
                  <p role="status" className="text-muted-foreground text-xs">
                    This team has no members to choose as supervisor.
                  </p>
                )}
              </Label>
            )}

            <div className="flex flex-wrap items-center gap-3">
              <Button
                type="button"
                disabled={!canPropose || save.isPending}
                onClick={() => {
                  save.reset();
                  setPending({
                    requestId: crypto.randomUUID(),
                    expectedRevision: current.revision,
                    mode: draftMode,
                    supervisorAgentId: draftMode === 'mesh' ? '' : selectedSupervisor,
                  });
                }}
              >
                Review change
              </Button>
              {!dirty && <p className="text-muted-foreground text-xs">No changes to apply.</p>}
            </div>
          </>
        ) : null}
      </div>

      {pending && current && (
        <Dialog
          open
          onOpenChange={(open) => {
            if (!open && !save.isPending) setPending(undefined);
          }}
        >
          <DialogContent className="max-h-[90dvh] overflow-y-auto sm:max-w-lg" showCloseButton={!save.isPending}>
            <DialogHeader>
              <DialogTitle>Apply direct message routes?</DialogTitle>
              <DialogDescription className="font-mono text-xs wrap-anywhere">
                Revision {pending.expectedRevision.toString()}
              </DialogDescription>
            </DialogHeader>
            <div className="grid gap-3 text-sm">
              <p>
                Change from <strong>{modeLabel(current.mode)}</strong>
                {current.mode === 'supervisor' ? (
                  <>
                    {' '}
                    (<bdi className="font-mono text-xs">{current.supervisorAgentId}</bdi>)
                  </>
                ) : null}{' '}
                to <strong>{modeLabel(pending.mode)}</strong>
                {pending.mode === 'supervisor' ? (
                  <>
                    {' '}
                    (<bdi className="font-mono text-xs">{pending.supervisorAgentId}</bdi>)
                  </>
                ) : null}
                .
              </p>
              <p className="text-muted-foreground text-xs">{consequences(pending.mode, pending.supervisorAgentId)}</p>
              {save.error && (
                <p role="alert" className="text-danger-ink text-sm">
                  {failure(ConnectError.from(save.error).code)}
                </p>
              )}
            </div>
            <DialogFooter>
              <Button
                type="button"
                variant="outline"
                disabled={save.isPending}
                onClick={() => {
                  if (!save.isPending) setPending(undefined);
                }}
              >
                Cancel
              </Button>
              <Button
                type="button"
                disabled={save.isPending}
                onClick={() => {
                  save.mutate({
                    requestId: pending.requestId,
                    expectedRevision: pending.expectedRevision,
                    mode: pending.mode,
                    supervisorAgentId: pending.supervisorAgentId,
                  });
                }}
              >
                {save.isPending ? 'Applying…' : save.error ? 'Retry apply' : 'Confirm apply'}
              </Button>
            </DialogFooter>
          </DialogContent>
        </Dialog>
      )}
    </Card>
  );
}
