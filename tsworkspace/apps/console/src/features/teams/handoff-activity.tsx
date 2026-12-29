import { Code, ConnectError } from '@connectrpc/connect';
import { useInfiniteQuery, useQuery, useQueryClient } from '@tanstack/react-query';
import { ArrowRightLeftIcon, BriefcaseIcon, HistoryIcon, ListOrderedIcon, RefreshCwIcon } from 'lucide-react';
import { useCallback, useEffect, useId, useMemo, useState } from 'react';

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
import { Textarea } from '@/components/ui/textarea';

import {
  activityClient,
  type ActivityClient,
  canRetireHandoff,
  type HandoffAction,
  type HandoffDecision,
  automaticWorkLabels,
  handoffStatusLabel,
  type HandoffEntry,
  turnRetryAction,
} from './activity-client';
import { AgentPresenceList } from './agent-presence';
import { delegationClient } from './delegation-client';
import { DelegationPanel } from './delegation-panel';
import { DeliveryReviews } from './delivery-reviews';
import { DirectRoutesPanel } from './direct-routes-panel';
import { HandoffCorrelation } from './handoff-correlation';
import { HandoffPaths } from './handoff-paths';
import { jobClient } from './job-client';
import { PendingReplies } from './pending-replies';
import { canOpenReviewCycle, hasReviewCycle, ReviewCyclePanel } from './review-cycle';
import { roleGrantClient } from './role-grant-client';
import { RoleGrantPanel } from './role-grant-panel';
import { sessionInputClient } from './session-input-client';
import { eligibleSessionInputHandoffs, SessionInputPanel } from './session-input-panel';
import { sessionToolPermissionClient } from './session-tool-permission-client';
import { SessionToolPermissionPanel } from './session-tool-permission-panel';
import { useTeamMutation } from './use-team-mutation';
import { workClient } from './work-client';
import { TeamWorkPanel } from './work-panel';

// Keep the live Team view current without overlapping GetActivity calls.
export const activityRefresh = { intervalMs: 5_000 };

const labels = {
  pause: 'Pause',
  resume: 'Resume',
  cancel: 'Cancel',
  request_review: 'Request review',
  approve_delivery: 'Approve delivery',
  retire: 'Retire',
  approve_turn_2: 'Approve turn 2',
  approve_turn_3: 'Approve turn 3',
} as const;

function activityKey(tag: string, project: string, teamId: string, beforeHandoffId?: string) {
  return beforeHandoffId === undefined
    ? (['handoff-activity', tag, project, teamId] as const)
    : (['handoff-activity', tag, project, teamId, beforeHandoffId] as const);
}

function historyKey(tag: string, project: string, teamId: string, handoffId: string) {
  return ['handoff-history', tag, project, teamId, handoffId] as const;
}

function authorized(error: unknown) {
  const code = error && ConnectError.from(error).code;
  return code !== Code.Unauthenticated && code !== Code.PermissionDenied;
}

function destructiveAction(action: HandoffAction) {
  return action === 'cancel' || action === 'retire';
}

function actionsFor(entry: HandoffEntry): HandoffAction[] {
  switch (entry.status) {
    case 'accepted':
    case 'queued':
      return ['pause', 'request_review', 'cancel'];
    case 'paused':
      return ['resume', 'request_review', 'cancel'];
    case 'awaiting_review':
      // Pause and resume cannot escape review; only a second admin or cancel.
      return ['approve_delivery', 'cancel'];
    case 'retirement_ready':
      return canRetireHandoff(entry) ? ['retire'] : [];
    case 'turn_retry_ready': {
      const action = turnRetryAction(entry);
      return action ? [action] : [];
    }
    default:
      // turns_exhausted, retired, turn_retry_approved, and turn_reserved stay read-only.
      return [];
  }
}

const turnRetryWarning =
  'The previous provider outcome may be unknown. Verify that call has stopped and check its effects before authorizing one additional attempt.';

const reviewScope: Partial<Record<HandoffAction, string>> = {
  request_review:
    'Hold delivery until a different Project administrator approves it. This replaces any existing pause.',
  approve_delivery: 'Release the hold on this delivery. The administrator who requested review cannot approve it.',
  retire:
    'Check the stopped Session first. Retiring this handoff permanently closes it without acknowledgment so the next message can be delivered. It cannot undo external actions.',
  approve_turn_2: turnRetryWarning,
  approve_turn_3: turnRetryWarning,
};

function needsSingleLineReason(action?: HandoffAction) {
  return action === 'retire' || action === 'approve_turn_2' || action === 'approve_turn_3';
}

function failure(code: Code, action?: HandoffAction) {
  switch (code) {
    case Code.PermissionDenied:
      return 'You do not have access to this handoff activity.';
    case Code.NotFound:
      return 'No handoff activity found for this team.';
    case Code.InvalidArgument:
      if (needsSingleLineReason(action)) return 'Enter a single-line reason of up to 4,096 bytes.';
      return 'Check the project and team IDs.';
    case Code.FailedPrecondition:
      return 'This handoff changed. Refresh and try again.';
    case Code.Aborted:
      if (action === 'approve_delivery') {
        return 'Check the latest decision history. Only a different Project administrator can approve a pending review.';
      }
      return 'This handoff changed. Refresh and try again.';
    case Code.DataLoss:
      return 'The activity response could not be verified.';
    default:
      return 'Handoff activity is unavailable. Try again.';
  }
}

function historyFailure(code: Code) {
  switch (code) {
    case Code.PermissionDenied:
      return 'You do not have access to this decision history.';
    case Code.NotFound:
      return 'No decision history found for this handoff.';
    case Code.InvalidArgument:
      return 'Check the project, team and handoff IDs.';
    case Code.FailedPrecondition:
    case Code.Aborted:
      return 'This handoff changed. Refresh and try again.';
    case Code.DataLoss:
      return 'The history response could not be verified.';
    default:
      return 'Decision history is unavailable. Try again.';
  }
}

function Controls({
  entry,
  canControl,
  project,
  teamId,
  tag,
  client,
  onUnauthenticated,
  onDenied,
}: {
  onDenied: () => void;
  onUnauthenticated: () => void;
  entry: HandoffEntry;
  canControl: boolean;
  project: string;
  teamId: string;
  tag: string;
  client: ActivityClient;
}) {
  const queries = useQueryClient();
  // Prefix covers the latest page and every exclusive cursor page for this team.
  const activityPrefix = activityKey(tag, project, teamId);
  const history = historyKey(tag, project, teamId, entry.handoffId);
  const [pending, setPending] = useState<{ action: HandoffAction; requestId: string; revision: bigint }>();
  const [reason, setReason] = useState('');
  const control = useTeamMutation({
    mutationFn: async ({
      action,
      requestId,
      reason,
      expectedRevision,
    }: {
      action: HandoffAction;
      requestId: string;
      reason: string;
      expectedRevision: bigint;
    }) =>
      client.controlHandoff({
        project,
        teamId,
        handoffId: entry.handoffId,
        expectedRevision,
        action,
        reason,
        requestId,
      }),
    onError: (error) => {
      const code = ConnectError.from(error).code;
      if (code === Code.Unauthenticated) {
        queries.removeQueries({ queryKey: activityPrefix });
        queries.removeQueries({ queryKey: history });
        onUnauthenticated();
      } else if (code === Code.PermissionDenied) {
        setPending(undefined);
        onDenied();
        queries.removeQueries({ queryKey: activityPrefix });
        queries.removeQueries({ queryKey: history });
      }
    },
    onSuccess: () => {
      setPending(undefined);
      setReason('');
      void queries.invalidateQueries({ queryKey: activityPrefix });
      void queries.invalidateQueries({ queryKey: history });
    },
  });
  const options = canControl ? actionsFor(entry) : [];
  if (!options.length) return null;
  const scope = pending ? reviewScope[pending.action] : undefined;
  const pendingDestructive = pending ? destructiveAction(pending.action) : false;
  const invalidReason =
    needsSingleLineReason(pending?.action) &&
    (/\p{Cc}/u.test(reason.trim()) || new TextEncoder().encode(reason.trim()).length > 4096);
  return (
    <div className="flex flex-wrap gap-2">
      {options.map((action) => (
        <Button
          key={action}
          size="sm"
          variant={destructiveAction(action) ? 'destructive' : 'outline'}
          onClick={() => {
            control.reset();
            setReason('');
            setPending({ action, requestId: crypto.randomUUID(), revision: entry.revision });
          }}
        >
          {labels[action]}
        </Button>
      ))}
      {pending && (
        <Dialog
          open
          onOpenChange={(open) => {
            if (!open && !control.isPending) setPending(undefined);
          }}
        >
          <DialogContent className="max-h-[90dvh] overflow-y-auto sm:max-w-lg" showCloseButton={!control.isPending}>
            <DialogHeader>
              <DialogTitle>{labels[pending.action]} handoff?</DialogTitle>
              <DialogDescription className="font-mono text-xs wrap-anywhere">
                {entry.handoffId} · revision {pending.revision.toString()}
              </DialogDescription>
            </DialogHeader>
            <div className="grid min-w-0 gap-3 wrap-anywhere">
              <p>
                {entry.senderAgentId} → {entry.recipientAgentId}
              </p>
              {scope && (
                <p className="text-sm">
                  {scope}
                  {pending.action !== 'retire'
                    ? ' This decision grants no tool permissions. Keep private message text out of the reason.'
                    : ' Keep private message text out of the reason.'}
                </p>
              )}
              <label className="grid gap-2 text-sm">
                Reason
                <Textarea
                  value={reason}
                  onChange={(event) => setReason(event.target.value)}
                  disabled={control.isPending || !!control.error}
                  required
                />
              </label>
              {invalidReason && <p role="alert">Enter a single-line reason of up to 4,096 bytes.</p>}
              {control.error && (
                <p role="alert" className="text-danger-ink">
                  {failure(ConnectError.from(control.error).code, pending.action)}
                </p>
              )}
            </div>
            <DialogFooter>
              <Button variant="ghost" disabled={control.isPending} onClick={() => setPending(undefined)}>
                Back
              </Button>
              <Button
                variant={pendingDestructive ? 'danger' : 'default'}
                disabled={control.isPending || !reason.trim() || invalidReason}
                onClick={() =>
                  control.mutate({
                    action: pending.action,
                    requestId: pending.requestId,
                    reason: reason.trim(),
                    expectedRevision: pending.revision,
                  })
                }
              >
                {control.isPending ? 'Submitting…' : 'Confirm ' + labels[pending.action].toLowerCase()}
              </Button>
            </DialogFooter>
          </DialogContent>
        </Dialog>
      )}
    </div>
  );
}

function when(ms: bigint) {
  const date = new Date(Number(ms));
  return Number.isFinite(date.getTime()) ? date.toISOString() : ms.toString();
}

function AutomaticWorkRow({ entry, onInspect }: { entry: HandoffEntry; onInspect: () => void }) {
  const workStatus = entry.automaticWorkStatus;
  return (
    <div className="flex flex-wrap items-center gap-2">
      {workStatus && (
        <Badge variant="outline" aria-label="Automatic work status" className="gap-1">
          {automaticWorkLabels[workStatus]}
        </Badge>
      )}
      <p aria-label="Automatic task ID" className="text-muted-foreground text-xs wrap-anywhere">
        Automatic task <bdi className="font-mono">{entry.automaticTaskId}</bdi>
      </p>
      <Button type="button" size="sm" variant="outline" onClick={onInspect}>
        <BriefcaseIcon aria-hidden /> Inspect work
      </Button>
    </div>
  );
}

function DecisionList({ decisions }: { decisions: HandoffDecision[] }) {
  if (!decisions.length) {
    return <p className="text-muted-foreground text-sm">No operator decisions for this handoff.</p>;
  }
  return (
    <ul className="divide-y rounded-md border" aria-label="Handoff decision history">
      {decisions.map((item) => (
        <li key={item.revision.toString()} className="grid gap-2 px-3 py-2">
          <div className="flex flex-wrap items-center gap-2">
            <Badge variant="secondary">{labels[item.action]}</Badge>
            <span className="text-muted-foreground font-mono text-xs">Revision {item.revision.toString()}</span>
            <time dateTime={when(item.timestampMs)} className="text-muted-foreground text-xs">
              {when(item.timestampMs)}
            </time>
          </div>
          <p className="font-mono text-sm wrap-anywhere">
            <span className="text-muted-foreground">Actor </span>
            <bdi>{item.actorId}</bdi>
          </p>
          <p className="text-sm wrap-anywhere whitespace-pre-wrap">
            <span className="text-muted-foreground">Reason </span>
            {item.reason}
          </p>
        </li>
      ))}
    </ul>
  );
}

function DecisionHistory({
  entry,
  project,
  teamId,
  tag,
  client,
  onUnauthenticated,
  onDenied,
}: {
  entry: HandoffEntry;
  project: string;
  teamId: string;
  tag: string;
  client: ActivityClient;
  onUnauthenticated: () => void;
  onDenied: () => void;
}) {
  const query = useInfiniteQuery({
    queryKey: [...historyKey(tag, project, teamId, entry.handoffId), entry.revision.toString()],
    initialPageParam: undefined as bigint | undefined,
    queryFn: ({ pageParam, signal }) =>
      client.getHandoffHistory({
        project,
        teamId,
        handoffId: entry.handoffId,
        beforeRevision: pageParam,
        signal,
      }),
    getNextPageParam: (page) => page.nextBeforeRevision || undefined,
    retry: false,
    refetchOnWindowFocus: false,
    gcTime: 0,
    networkMode: 'always',
  });
  const error = query.error && ConnectError.from(query.error).code;
  useEffect(() => {
    if (error === Code.Unauthenticated) onUnauthenticated();
    else if (error === Code.PermissionDenied) onDenied();
  }, [error, onUnauthenticated, onDenied]);
  const decisions = query.data?.pages.flatMap((page) => page.decisions) ?? [];
  return (
    <div className="bg-muted/30 grid gap-3 rounded-md border p-3" aria-live="polite">
      <div className="flex flex-wrap items-center gap-2">
        <HistoryIcon aria-hidden className="text-primary-ink size-4" />
        <span className="text-sm font-medium">Decision history</span>
        <bdi className="text-muted-foreground font-mono text-xs wrap-anywhere">{entry.handoffId}</bdi>
        <Button
          type="button"
          size="sm"
          variant="outline"
          className="ml-auto"
          disabled={query.isFetching}
          onClick={() => void query.refetch()}
        >
          <RefreshCwIcon aria-hidden /> Refresh history
        </Button>
      </div>
      {query.isPending ? (
        <p role="status" className="text-sm">
          Loading decision history…
        </p>
      ) : error ? (
        <p role="alert" className="text-danger-ink text-sm">
          {historyFailure(error)}
        </p>
      ) : (
        <>
          <DecisionList decisions={decisions} />
          {query.hasNextPage && (
            <Button
              type="button"
              size="sm"
              variant="outline"
              disabled={query.isFetching}
              onClick={() => void query.fetchNextPage()}
            >
              {query.isFetchingNextPage ? 'Loading earlier…' : 'Load earlier decisions'}
            </Button>
          )}
        </>
      )}
    </div>
  );
}

type ActivityPanelProps = {
  project: string;
  memberIds?: readonly string[];
  teamId: string;
  tag: string;
  onUnauthenticated: () => void;
  client?: ActivityClient;
};

export function HandoffActivityPanel(props: ActivityPanelProps) {
  // Start on the latest page before any request can carry another scope's cursor.
  return <ScopedActivity key={JSON.stringify([props.tag, props.project, props.teamId])} {...props} />;
}

function ScopedActivity({ project, memberIds, teamId, tag, onUnauthenticated, client: injected }: ActivityPanelProps) {
  const queries = useQueryClient();
  const client = useMemo(() => injected ?? activityClient(tag), [injected, tag]);
  const [beforeHandoffId, setBeforeHandoffId] = useState<string>();
  const key = activityKey(tag, project, teamId, beforeHandoffId);
  const activityPrefix = useMemo(() => activityKey(tag, project, teamId), [tag, project, teamId]);
  const [expired, setExpired] = useState(false);
  const [denied, setDenied] = useState(false);
  const [reviewing, setReviewing] = useState(false);
  const listId = useId();
  const [selectedId, setSelectedId] = useState<string>();
  const [reviewCycleId, setReviewCycleId] = useState<string>();
  function selectHandoff(id: string) {
    setSelectedId(id);
    setReviewCycleId(undefined);
    document.getElementById(listId + id)?.focus();
  }
  const [inspectTaskId, setInspectTaskId] = useState<string>();
  const workPanelId = useId();
  const clearTransient = useCallback(() => {
    setSelectedId(undefined);
    setReviewCycleId(undefined);
    setInspectTaskId(undefined);
  }, []);
  const query = useQuery({
    queryKey: key,
    queryFn: ({ signal }) =>
      beforeHandoffId === undefined
        ? client.getActivity(project, teamId, signal)
        : client.getActivity(project, teamId, signal, beforeHandoffId),
    retry: false,
    enabled: !expired && !denied,
    refetchOnWindowFocus: false,
    gcTime: 0,
    networkMode: 'always',
    refetchInterval: (current) => {
      if (typeof document === 'undefined' || document.visibilityState === 'hidden') return false;
      if (!authorized(current.state.error)) return false;
      if (beforeHandoffId && current.state.error && ConnectError.from(current.state.error).code === Code.NotFound)
        return false;
      return activityRefresh.intervalMs;
    },
    refetchIntervalInBackground: false,
  });
  const error = denied ? Code.PermissionDenied : query.error && ConnectError.from(query.error).code;
  useEffect(() => {
    if (error !== Code.Unauthenticated && error !== Code.PermissionDenied) return;
    clearTransient();
    queries.removeQueries({ queryKey: activityPrefix });
    queries.removeQueries({ queryKey: ['handoff-history', tag, project, teamId] });
    if (error === Code.Unauthenticated) {
      setExpired(true);
      onUnauthenticated();
    } else {
      setDenied(true);
    }
  }, [error, onUnauthenticated, clearTransient, queries, activityPrefix, tag, project, teamId]);
  useEffect(() => {
    const stop = () => {
      void queries.cancelQueries({ queryKey: activityPrefix });
    };
    const onVisibility = () => {
      if (document.visibilityState === 'hidden') {
        clearTransient();
        stop();
      } else if (!expired && !denied && authorized(query.error)) {
        setReviewing(true);
        // Prefix refresh: keep the active exclusive cursor page without depending on it here.
        void queries.invalidateQueries({ queryKey: activityPrefix }).finally(() => setReviewing(false));
      }
    };
    document.addEventListener('visibilitychange', onVisibility);
    return () => {
      document.removeEventListener('visibilitychange', onVisibility);
      stop();
      clearTransient();
      queries.removeQueries({ queryKey: ['handoff-history', tag, project, teamId] });
      queries.removeQueries({ queryKey: ['handoff-review-cycle', tag, project, teamId] });
      queries.removeQueries({ queryKey: ['team-session-input', tag, project, teamId] });
      queries.removeQueries({ queryKey: ['team-session-tool-permission', tag, project, teamId] });
    };
  }, [tag, project, teamId, queries, expired, denied, query.error, activityPrefix, clearTransient]);
  const grants = useMemo(() => roleGrantClient(tag), [tag]);
  const delegations = useMemo(() => delegationClient(tag), [tag]);
  const [grantEpoch, setGrantEpoch] = useState(0);
  const clearInspection = useCallback(() => setGrantEpoch((epoch) => epoch + 1), []);
  const inputs = useMemo(() => sessionInputClient(tag), [tag]);
  const toolPermissions = useMemo(() => sessionToolPermissionClient(tag), [tag]);
  const work = useMemo(() => workClient(tag), [tag]);
  const jobs = useMemo(() => jobClient(tag), [tag]);
  // Keep the reader mounted across refreshes. Hide and disable it until
  // the host reconfirms access and the handoff is still eligible.
  const catalog = error || expired ? undefined : query.data;
  const activity = reviewing ? undefined : catalog;
  // A roster refresh can remove a participant before activity is refreshed.
  const members = useMemo(() => memberIds && new Set(memberIds), [memberIds]);
  const catalogEntries = useMemo(() => {
    if (!catalog) return [];
    if (!members) return catalog.entries;
    return catalog.entries.filter((item) => members.has(item.senderAgentId) && members.has(item.recipientAgentId));
  }, [catalog, members]);
  const visibleEntries = activity ? catalogEntries : [];
  const visibleAgents = useMemo(() => {
    if (!activity) return [];
    return members ? activity.agents.filter((agent) => members.has(agent.agentId)) : activity.agents;
  }, [activity, members]);
  const workEntries = activity?.canManageWork ? visibleEntries : [];
  const inspected = inspectTaskId ? workEntries.find((item) => item.automaticTaskId === inspectTaskId) : undefined;
  useEffect(() => {
    if (!inspected) setInspectTaskId(undefined);
  }, [inspected]);
  const loading = (!denied && !expired && query.isPending) || reviewing;
  useEffect(() => {
    if (selectedId && !visibleEntries.some((item) => item.handoffId === selectedId)) {
      setSelectedId(undefined);
      setReviewCycleId(undefined);
    }
  }, [selectedId, visibleEntries]);
  useEffect(() => {
    if (reviewCycleId && reviewCycleId !== selectedId) setReviewCycleId(undefined);
  }, [reviewCycleId, selectedId]);
  function changePage(cursor?: string) {
    clearTransient();
    setBeforeHandoffId(cursor);
  }
  if (expired || error === Code.Unauthenticated) return null;
  const next = activity?.nextBeforeHandoffId;
  const pagingControls =
    beforeHandoffId !== undefined || next ? (
      <div className="flex flex-wrap gap-2 p-4 pt-0">
        {beforeHandoffId !== undefined && (
          <Button type="button" size="sm" variant="outline" disabled={loading} onClick={() => changePage()}>
            Latest handoffs
          </Button>
        )}
        {next && (
          <Button type="button" size="sm" variant="outline" disabled={loading} onClick={() => changePage(next)}>
            Older handoffs
          </Button>
        )}
      </div>
    ) : null;
  return (
    <>
      <Card>
        <CardHeader className="flex-wrap">
          <CardTitle className="flex items-center gap-2">
            <ArrowRightLeftIcon aria-hidden className="text-primary-ink size-4" /> Handoff activity
            {!loading && activity && <Badge variant="secondary">{visibleEntries.length}</Badge>}
          </CardTitle>
          <Button
            type="button"
            variant="outline"
            size="sm"
            disabled={query.isFetching || reviewing}
            onClick={() => {
              setReviewing(true);
              setDenied(false);
              clearTransient();
              void query.refetch().finally(() => setReviewing(false));
            }}
          >
            <RefreshCwIcon aria-hidden /> Refresh activity
          </Button>
        </CardHeader>
        {!loading && activity && (
          <>
            <AgentPresenceList
              key={grantEpoch}
              agents={visibleAgents}
              grants={
                activity.canManageRoles && activity.canManageWork
                  ? {
                      tag,
                      projectId: project,
                      teamId,
                      memberIds,
                      client: grants,
                      onUnauthenticated,
                    }
                  : undefined
              }
            />
            <DeliveryReviews entries={visibleEntries} selectedId={selectedId} onSelect={selectHandoff} />
            <PendingReplies entries={visibleEntries} selectedId={selectedId} onSelect={selectHandoff} />
            <HandoffPaths
              memberIds={memberIds}
              agents={visibleAgents}
              entries={visibleEntries}
              selectedId={selectedId}
              onSelect={selectHandoff}
            />
          </>
        )}
        <div aria-live="polite">
          {loading ? (
            <p role="status" className="p-4">
              Loading handoff activity…
            </p>
          ) : error ? (
            <p role="alert" className="text-danger-ink p-4">
              {beforeHandoffId && error === Code.NotFound
                ? 'This page is no longer available. Return to the latest handoffs.'
                : failure(error)}
            </p>
          ) : activity && visibleEntries.length ? (
            <ul className="divide-y" aria-label="Handoff activity">
              {visibleEntries.map((item) => (
                <li
                  key={item.handoffId}
                  id={listId + item.handoffId}
                  tabIndex={-1}
                  className="focus-visible:ring-ring grid gap-3 px-4 py-3 focus-visible:ring-2"
                >
                  <div className="flex flex-wrap items-center gap-2">
                    {item.status === 'awaiting_review' ? (
                      <Badge variant="outline" aria-label="Pending delivery review">
                        {handoffStatusLabel(item.status)}
                      </Badge>
                    ) : item.status === 'retirement_ready' ? (
                      <Badge variant="outline" aria-label="Ready to retire">
                        {handoffStatusLabel(item.status)}
                      </Badge>
                    ) : item.status === 'retired' ? (
                      <Badge variant="secondary" aria-label="Retired handoff">
                        {handoffStatusLabel(item.status)}
                      </Badge>
                    ) : item.status === 'turn_retry_ready' ? (
                      <Badge variant="outline" aria-label="Waiting for retry approval">
                        {handoffStatusLabel(item.status)}
                      </Badge>
                    ) : item.status === 'turn_retry_approved' ? (
                      <Badge variant="secondary" aria-label="Next attempt authorized">
                        {handoffStatusLabel(item.status)}
                      </Badge>
                    ) : item.status === 'turn_reserved' ? (
                      <Badge variant="outline" aria-label="Turn reserved">
                        {handoffStatusLabel(item.status)}
                      </Badge>
                    ) : (
                      <Badge variant="secondary">{handoffStatusLabel(item.status)}</Badge>
                    )}
                    <bdi className="font-mono text-xs wrap-anywhere">{item.handoffId}</bdi>
                    <span className="text-muted-foreground font-mono text-xs">Revision {item.revision.toString()}</span>
                  </div>
                  <p className="font-mono text-sm wrap-anywhere whitespace-pre-wrap">
                    <bdi>{item.senderAgentId}</bdi>
                    {' → '}
                    <bdi>{item.recipientAgentId}</bdi>
                  </p>
                  {item.status === 'turns_exhausted' && (
                    <p className="text-muted-foreground text-sm">
                      The last turn may still be running. Check the bound Session and any external actions before
                      retrying.
                    </p>
                  )}
                  {item.status === 'retirement_ready' && (
                    <p className="text-muted-foreground text-sm">
                      The recipient detached after using all automatic turns. Check for external actions before you
                      unblock the inbox.
                    </p>
                  )}
                  {item.status === 'turn_retry_ready' && (
                    <p className="text-muted-foreground text-sm">
                      The recipient detached after a reserved turn. The previous provider outcome may be unknown. Verify
                      that call has stopped and check its effects before approving another attempt.
                    </p>
                  )}
                  {item.status === 'turn_retry_approved' && (
                    <p className="text-muted-foreground text-sm">
                      A signed administrator authorized one more automatic attempt. This grants no tool permissions.
                    </p>
                  )}
                  {item.status === 'turn_reserved' && (
                    <p className="text-muted-foreground text-sm">
                      This handoff is attached with a reserved turn. A provider call may still be outstanding.
                    </p>
                  )}
                  {item.replyTo && (
                    <p className="text-muted-foreground font-mono text-xs wrap-anywhere">
                      Reply to <bdi>{item.replyTo}</bdi>
                    </p>
                  )}
                  {activity.canManageWork && item.automaticTaskId && (
                    <AutomaticWorkRow
                      entry={item}
                      onInspect={() => {
                        setInspectTaskId(item.automaticTaskId);
                        document.getElementById(workPanelId)?.focus();
                      }}
                    />
                  )}
                  {item.reservedTurns !== undefined && item.turnLimit !== undefined && (
                    <p aria-label="Automatic turns reserved" className="text-muted-foreground text-xs">
                      Automatic turns reserved · {item.reservedTurns} of {item.turnLimit}
                    </p>
                  )}
                  <time dateTime={when(item.timestampMs)} className="text-muted-foreground text-xs">
                    {when(item.timestampMs)}
                  </time>
                  <div className="flex flex-wrap gap-2">
                    <Button
                      type="button"
                      size="sm"
                      variant={selectedId === item.handoffId ? 'default' : 'outline'}
                      aria-pressed={selectedId === item.handoffId}
                      onClick={() =>
                        setSelectedId((current) => (current === item.handoffId ? undefined : item.handoffId))
                      }
                    >
                      <HistoryIcon aria-hidden />
                      {selectedId === item.handoffId ? 'Hide history' : 'Decision history'}
                    </Button>
                    <Controls
                      key={item.handoffId}
                      entry={item}
                      canControl={activity.canControl}
                      project={project}
                      teamId={teamId}
                      tag={tag}
                      client={client}
                      onDenied={() => {
                        setDenied(true);
                        clearTransient();
                      }}
                      onUnauthenticated={() => {
                        setExpired(true);
                        clearTransient();
                        onUnauthenticated();
                      }}
                    />
                  </div>
                  {selectedId === item.handoffId && (
                    <>
                      <HandoffCorrelation
                        selected={item}
                        entries={visibleEntries}
                        workEntries={workEntries}
                        onSelect={selectHandoff}
                      />
                      <DecisionHistory
                        entry={item}
                        project={project}
                        teamId={teamId}
                        tag={tag}
                        client={client}
                        onDenied={() => {
                          setDenied(true);
                          clearTransient();
                        }}
                        onUnauthenticated={() => {
                          setExpired(true);
                          clearTransient();
                          onUnauthenticated();
                        }}
                      />
                      {hasReviewCycle(client) && canOpenReviewCycle(item) && (
                        <div className="flex flex-wrap gap-2">
                          <Button
                            type="button"
                            size="sm"
                            variant={reviewCycleId === item.handoffId ? 'default' : 'outline'}
                            aria-pressed={reviewCycleId === item.handoffId}
                            onClick={() =>
                              setReviewCycleId((current) => (current === item.handoffId ? undefined : item.handoffId))
                            }
                          >
                            <ListOrderedIcon aria-hidden />
                            {reviewCycleId === item.handoffId ? 'Hide review cycle' : 'View review cycle'}
                          </Button>
                        </div>
                      )}
                      {reviewCycleId === item.handoffId && canOpenReviewCycle(item) && hasReviewCycle(client) && (
                        <ReviewCyclePanel
                          project={project}
                          teamId={teamId}
                          tag={tag}
                          reviewHandoffId={item.handoffId}
                          client={client}
                          onDenied={() => {
                            setDenied(true);
                            clearTransient();
                          }}
                          onUnauthenticated={() => {
                            setExpired(true);
                            clearTransient();
                            onUnauthenticated();
                          }}
                        />
                      )}
                    </>
                  )}
                </li>
              ))}
            </ul>
          ) : (
            <p className="text-muted-foreground p-6 text-center text-sm">
              {activity?.entries.length
                ? 'No handoffs between current members on this page.'
                : beforeHandoffId
                  ? 'No older handoffs are available.'
                  : 'No handoff activity for this team.'}
            </p>
          )}
        </div>
        {!loading && error !== Code.PermissionDenied && pagingControls}
      </Card>
      {catalog?.canControl &&
        catalog.sessionInputEnabled &&
        eligibleSessionInputHandoffs(catalogEntries).length > 0 && (
          <fieldset hidden={reviewing} disabled={reviewing} className="min-w-0">
            <SessionInputPanel
              key={JSON.stringify([tag, project, teamId, 'session-input'])}
              tag={tag}
              project={project}
              teamId={teamId}
              entries={catalogEntries}
              client={inputs}
              onUnauthenticated={onUnauthenticated}
            />
          </fieldset>
        )}
      {catalog?.canControl && catalog.sessionToolPermissionsEnabled && (
        <fieldset hidden={reviewing} disabled={reviewing} className="min-w-0">
          <SessionToolPermissionPanel
            key={JSON.stringify([tag, project, teamId, 'session-tool-permission'])}
            tag={tag}
            project={project}
            teamId={teamId}
            client={toolPermissions}
            onUnauthenticated={onUnauthenticated}
          />
        </fieldset>
      )}
      {activity?.canControl && memberIds && (
        <DirectRoutesPanel
          key={tag}
          activity={{ entries: visibleEntries, onSelect: selectHandoff }}
          tag={tag}
          project={project}
          teamId={teamId}
          memberIds={memberIds}
          onUnauthenticated={onUnauthenticated}
        />
      )}
      {activity?.canManageRoles && activity.canManageWork && (
        <RoleGrantPanel
          client={grants}
          delegations={activity.canManageDelegations ? delegations : undefined}
          onGrantInvalidated={clearInspection}
          key={JSON.stringify(['role-grant', tag, project, teamId])}
          tag={tag}
          project={project}
          teamId={teamId}
          agents={visibleAgents}
          onUnauthenticated={onUnauthenticated}
        />
      )}
      {activity?.canManageRoles && activity.canManageWork && activity.canManageDelegations && (
        <DelegationPanel
          client={delegations}
          roleGrants={grants}
          onDelegationInvalidated={clearInspection}
          key={JSON.stringify(['delegation', tag, project, teamId])}
          tag={tag}
          project={project}
          teamId={teamId}
          agents={visibleAgents}
          onUnauthenticated={onUnauthenticated}
        />
      )}
      {activity?.canManageWork && (
        <div id={workPanelId} tabIndex={-1} className="focus-visible:ring-ring rounded-lg focus-visible:ring-2">
          <TeamWorkPanel
            key={tag}
            project={project}
            teamId={teamId}
            admin
            work={work}
            jobs={jobs}
            activityEntries={workEntries}
            inspection={inspected}
            onCloseInspection={() => setInspectTaskId(undefined)}
            onUnauthenticated={onUnauthenticated}
          />
        </div>
      )}
    </>
  );
}
