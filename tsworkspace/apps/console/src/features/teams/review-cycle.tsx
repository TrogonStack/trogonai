import { Code, ConnectError } from '@connectrpc/connect';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { ListOrderedIcon, RefreshCwIcon } from 'lucide-react';
import { useEffect, useMemo } from 'react';

import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';

import { type ActivityClient, automaticWorkLabels, handoffStatusLabel, type HandoffEntry } from './activity-client';

/** Causal labels for the six verified acknowledged rows returned by GetReviewCycle. */
export const reviewCycleStepLabels = [
  'Original assignment',
  'Implementation',
  'Review request',
  'Feedback',
  'Revision request',
  'Final reply',
] as const;

/** Visible polling cadence for an open review cycle. Tests may shorten it. */
export const reviewCycleRefresh = { intervalMs: 5_000 };

export type ReviewCycleClient = Required<Pick<ActivityClient, 'getReviewCycle'>>;

/** True when the injected client exposes GetReviewCycle. */
export function hasReviewCycle(client: ActivityClient): client is ActivityClient & ReviewCycleClient {
  return typeof client.getReviewCycle === 'function';
}

/**
 * Acknowledged private role review request with verified completed automatic Work.
 * The host anchors GetReviewCycle on this row only.
 */
export function canOpenReviewCycle(entry: HandoffEntry): boolean {
  return (
    entry.status === 'acknowledged' &&
    !entry.replyTo &&
    entry.requestedWork !== undefined &&
    entry.automaticTaskId !== undefined &&
    entry.automaticWorkStatus === 'completed'
  );
}

function reviewCycleKey(tag: string, project: string, teamId: string, reviewHandoffId: string) {
  return ['handoff-review-cycle', tag, project, teamId, reviewHandoffId] as const;
}

function when(ms: bigint) {
  const date = new Date(Number(ms));
  return Number.isFinite(date.getTime()) ? date.toISOString() : ms.toString();
}

function StepRow({ entry, label, index }: { entry: HandoffEntry; label: string; index: number }) {
  const work = entry.automaticWorkStatus;
  return (
    <li className="grid gap-2 px-3 py-2">
      <div className="flex flex-wrap items-center gap-2">
        <span className="text-muted-foreground font-mono text-xs">{index + 1}</span>
        <span className="text-sm font-medium">{label}</span>
        <Badge variant="secondary">{handoffStatusLabel(entry.status)}</Badge>
        {work && (
          <Badge variant="outline" aria-label="Automatic work status">
            {automaticWorkLabels[work]}
          </Badge>
        )}
      </div>
      <p className="font-mono text-sm wrap-anywhere whitespace-pre-wrap">
        <bdi>{entry.senderAgentId}</bdi>
        {' → '}
        <bdi>{entry.recipientAgentId}</bdi>
      </p>
      <p className="text-muted-foreground font-mono text-xs wrap-anywhere">
        Handoff <bdi>{entry.handoffId}</bdi>
      </p>
      <time dateTime={when(entry.timestampMs)} className="text-muted-foreground text-xs">
        {when(entry.timestampMs)}
      </time>
    </li>
  );
}

type ReviewCyclePanelProps = {
  project: string;
  teamId: string;
  tag: string;
  reviewHandoffId: string;
  client: ReviewCycleClient;
  onUnauthenticated: () => void;
  onDenied: () => void;
};

/**
 * Read-only six-step review timeline for a verified role-review request.
 * Never surfaces private message text; incomplete or missing cycles stay soft.
 */
export function ReviewCyclePanel({
  project,
  teamId,
  tag,
  reviewHandoffId,
  client,
  onUnauthenticated,
  onDenied,
}: ReviewCyclePanelProps) {
  const queries = useQueryClient();
  const key = useMemo(
    () => reviewCycleKey(tag, project, teamId, reviewHandoffId),
    [tag, project, teamId, reviewHandoffId],
  );
  const query = useQuery({
    queryKey: key,
    queryFn: ({ signal }) =>
      client.getReviewCycle({
        project,
        teamId,
        reviewHandoffId,
        signal,
      }),
    retry: false,
    refetchOnWindowFocus: false,
    gcTime: 0,
    networkMode: 'always',
    refetchInterval: (current) => {
      if (typeof document === 'undefined' || document.visibilityState === 'hidden') return false;
      const err = current.state.error && ConnectError.from(current.state.error).code;
      if (err === Code.Unauthenticated || err === Code.PermissionDenied) return false;
      return reviewCycleRefresh.intervalMs;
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
    if (code === Code.Unauthenticated) onUnauthenticated();
    else if (code === Code.PermissionDenied) onDenied();
  }, [code, onUnauthenticated, onDenied]);

  if (code === Code.Unauthenticated) return null;

  // The review request anchors the six entries to the open handoff.
  const mismatch = !!query.data && query.data.length === 6 && query.data[2]?.handoffId !== reviewHandoffId;
  // Drop every prior row on error (including NotFound after archival) even when the
  // review handoff id is unchanged and React Query still holds the last success.
  const entries = code || mismatch || query.isPending ? undefined : query.data;
  const complete = entries?.length === 6 ? entries : undefined;

  return (
    <section aria-label="Review cycle" aria-live="polite" className="bg-muted/30 grid gap-3 rounded-md border p-3">
      <div className="flex flex-wrap items-center gap-2">
        <ListOrderedIcon aria-hidden className="text-primary-ink size-4" />
        <span className="text-sm font-medium">Review cycle</span>
        <bdi className="text-muted-foreground font-mono text-xs wrap-anywhere">{reviewHandoffId}</bdi>
        <Button
          type="button"
          size="sm"
          variant="outline"
          className="ml-auto"
          disabled={query.isFetching}
          onClick={() => void query.refetch()}
        >
          <RefreshCwIcon aria-hidden /> Refresh cycle
        </Button>
      </div>
      {query.isPending ? (
        <p role="status" className="text-sm">
          Loading review cycle…
        </p>
      ) : code === Code.PermissionDenied ? (
        <p role="alert" className="text-danger-ink text-sm">
          You do not have access to this review cycle.
        </p>
      ) : code === Code.NotFound ? (
        <p role="status" className="text-muted-foreground text-sm">
          No complete review cycle is available for this handoff.
        </p>
      ) : code || mismatch ? (
        <p role="status" className="text-muted-foreground text-sm">
          Review cycle details are unavailable.
        </p>
      ) : complete ? (
        <ol className="divide-y rounded-md border" aria-label="Review cycle steps">
          {complete.map((entry, index) => (
            <StepRow key={entry.handoffId} entry={entry} label={reviewCycleStepLabels[index]!} index={index} />
          ))}
        </ol>
      ) : (
        <p role="status" className="text-muted-foreground text-sm">
          The review cycle is incomplete.
        </p>
      )}
    </section>
  );
}
