import { Code, ConnectError } from '@connectrpc/connect';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { ListChecksIcon, RefreshCwIcon } from 'lucide-react';
import { useEffect, useMemo, useState } from 'react';

import { NativeSelect } from '@/components/field';
import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { Card, CardHeader, CardTitle } from '@/components/ui/card';
import { Label } from '@/components/ui/label';

import type { HandoffEntry } from './activity-client';
import { PendingSessionReviews } from './pending-session-reviews';
import {
  sessionInputClient,
  sessionInputDecisions,
  type SessionInputClient,
  type SessionInputDecision,
  type SessionInputView,
} from './session-input-client';
import {
  formatSessionInputExpiry,
  formatSessionInputRemaining,
  sessionInputChoiceLabels,
  sessionInputDecisionLabels,
  sessionInputExpired,
  sessionInputFailure,
  sessionInputQuestion,
  sessionInputStateLabels,
  useSessionInputExpired,
  useSessionInputNow,
} from './session-input-display';
import { useTeamMutation } from './use-team-mutation';

const eligibleStatuses = new Set(['prepared', 'turns_exhausted']);

function inputKey(tag: string, projectId: string, teamId: string, handoffId: string) {
  return ['team-session-input', tag, projectId, teamId, handoffId] as const;
}

function handoffLabel(entry: HandoffEntry) {
  return `${entry.senderAgentId} → ${entry.recipientAgentId} · ${entry.handoffId}`;
}

function inverseAgents(a: HandoffEntry, b: HandoffEntry) {
  return a.senderAgentId === b.recipientAgentId && a.recipientAgentId === b.senderAgentId;
}

/** True when this page already shows a reply committed against the original. */
function hasVisibleCommittedReply(original: HandoffEntry, entries: readonly HandoffEntry[]) {
  return entries.some(
    (entry) =>
      entry.handoffId !== original.handoffId && entry.replyTo === original.handoffId && inverseAgents(original, entry),
  );
}

/**
 * Direct prepared or turns_exhausted originals with a reserved turn.
 * Role requests, replies, and originals that already show a committed reply
 * on this page stay out of the picker.
 */
export function eligibleSessionInputHandoffs(entries: readonly HandoffEntry[]): HandoffEntry[] {
  const seen = new Set<string>();
  const listed: HandoffEntry[] = [];
  for (const entry of entries) {
    if (
      !entry.handoffId.trim() ||
      !eligibleStatuses.has(entry.status) ||
      entry.replyTo ||
      entry.requestedWork !== undefined ||
      entry.reservedTurns === undefined ||
      entry.reservedTurns < 1 ||
      seen.has(entry.handoffId) ||
      hasVisibleCommittedReply(entry, entries)
    ) {
      continue;
    }
    seen.add(entry.handoffId);
    listed.push(entry);
  }
  return listed;
}

type PanelProps = {
  project: string;
  teamId: string;
  tag: string;
  entries: readonly HandoffEntry[];
  onUnauthenticated: () => void;
  client?: SessionInputClient;
};

export function SessionInputPanel(props: PanelProps) {
  return <SessionInputPanelView key={JSON.stringify([props.tag, props.project, props.teamId])} {...props} />;
}

function SessionInputPanelView({ project, teamId, tag, entries, onUnauthenticated, client }: PanelProps) {
  const queries = useQueryClient();
  const transport = useMemo(() => client ?? sessionInputClient(tag), [client, tag]);
  const choices = eligibleSessionInputHandoffs(entries);
  const [selection, select] = useState('');
  const selected = choices.find((entry) => entry.handoffId === selection);
  const [loaded, setLoaded] = useState(false);
  const [signedOut, setSignedOut] = useState(false);

  useEffect(() => {
    if (!selected) {
      select('');
      setLoaded(false);
    }
  }, [selected]);

  useEffect(() => {
    return () => {
      void queries.cancelQueries({ queryKey: ['team-session-input', tag, project, teamId] });
      queries.removeQueries({ queryKey: ['team-session-input', tag, project, teamId] });
    };
  }, [queries, tag, project, teamId]);

  if (signedOut) return null;

  function unload() {
    setLoaded(false);
    void queries.cancelQueries({ queryKey: ['team-session-input', tag, project, teamId] });
    queries.removeQueries({ queryKey: ['team-session-input', tag, project, teamId] });
  }

  return (
    <Card>
      <CardHeader>
        <CardTitle className="flex items-center gap-2">
          <ListChecksIcon aria-hidden className="text-primary-ink size-4" />
          Review choice
        </CardTitle>
      </CardHeader>
      <div className="grid gap-4 p-4">
        <p className="text-muted-foreground text-sm">
          Choose the next review for a prepared handoff. This does not change permissions.
        </p>
        {!choices.length ? (
          <p role="status">No prepared or exhausted handoffs on this page.</p>
        ) : (
          <>
            <div className="flex flex-wrap items-end gap-3">
              <Label className="grid min-w-[16rem] flex-1 gap-2 text-sm">
                Eligible handoff
                <NativeSelect
                  label="Eligible handoff"
                  value={selected ? selection : ''}
                  options={[
                    { value: '', label: 'Select a handoff' },
                    ...choices.map((entry) => ({
                      value: entry.handoffId,
                      label: handoffLabel(entry),
                    })),
                  ]}
                  onChange={(value) => {
                    unload();
                    select(value);
                  }}
                />
              </Label>
              <Button type="button" disabled={!selected || loaded} onClick={() => setLoaded(true)}>
                Load review choice
              </Button>
            </div>
            {!loaded && (
              <PendingSessionReviews
                projectId={project}
                teamId={teamId}
                choices={choices}
                client={transport}
                key={JSON.stringify([
                  selection,
                  choices.map(({ handoffId, revision }) => [handoffId, String(revision)]),
                ])}
                onOpen={(handoffId) => {
                  select(handoffId);
                  setLoaded(true);
                }}
                onUnauthenticated={() => {
                  unload();
                  setSignedOut(true);
                  onUnauthenticated();
                }}
              />
            )}
            {selected && loaded && (
              <SessionInputReader
                key={JSON.stringify([tag, project, teamId, selected.handoffId])}
                tag={tag}
                projectId={project}
                teamId={teamId}
                handoffId={selected.handoffId}
                onBack={unload}
                client={transport}
                onUnauthenticated={() => {
                  unload();
                  setSignedOut(true);
                  onUnauthenticated();
                }}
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
  projectId: string;
  teamId: string;
  handoffId: string;
  client: SessionInputClient;
  onBack: () => void;
  onUnauthenticated: () => void;
};

function SessionInputReader({ tag, projectId, teamId, handoffId, client, onBack, onUnauthenticated }: ReaderProps) {
  const queries = useQueryClient();
  const key = useMemo(() => inputKey(tag, projectId, teamId, handoffId), [tag, projectId, teamId, handoffId]);
  const [reviewing, setReviewing] = useState(false);
  const [loadGeneration, setLoadGeneration] = useState(0);
  const [unconfirmed, setUnconfirmed] = useState<{ requestId: string; revision: bigint }>();
  const scope = useMemo(() => ({ projectId, teamId, handoffId }), [projectId, teamId, handoffId]);

  const reread = () => {
    setReviewing(true);
    setLoadGeneration((generation) => generation + 1);
  };

  const answer = useTeamMutation({
    mutationFn: async (input: Parameters<SessionInputClient['answerSessionInput']>[0]) => {
      // The offline guard runs before dispatch. Only a dispatched decision can have a lost reply.
      try {
        await client.answerSessionInput(input);
        return undefined;
      } catch (error) {
        const code = ConnectError.from(error).code;
        if (![Code.Unavailable, Code.DeadlineExceeded, Code.Unknown, Code.DataLoss].includes(code)) throw error;
        return { requestId: input.requestId, revision: input.expectedRevision };
      }
    },
    onMutate: () => queries.cancelQueries({ queryKey: key }),
    onSuccess: (uncertain) => {
      // Ask the host what happened without replaying the decision.
      setUnconfirmed(uncertain);
      answer.reset();
      reread();
    },
  });

  const query = useQuery({
    queryKey: [...key, loadGeneration],
    queryFn: ({ signal }) => client.getSessionInput({ ...scope, signal }),
    retry: false,
    gcTime: 0,
    staleTime: 0,
    networkMode: 'always',
    refetchOnMount: 'always',
    enabled: !answer.isPending && !answer.isError,
    refetchOnWindowFocus: (current) => !current.state.error,
    refetchInterval: (current) => {
      const { data, error } = current.state;
      if (error || data?.state !== 'pending' || data.handoffId !== handoffId) return false;
      return sessionInputExpired(data.expiresAtMs, Date.now()) ? false : 5_000;
    },
    refetchIntervalInBackground: false,
  });

  useEffect(() => {
    return () => {
      void queries.cancelQueries({ queryKey: key });
      queries.removeQueries({ queryKey: key });
    };
  }, [queries, key]);

  useEffect(() => {
    if (!reviewing) return;
    if (query.isFetching || query.isPending) return;
    setReviewing(false);
  }, [reviewing, query.isFetching, query.isPending, loadGeneration]);

  const queryCode = query.error && ConnectError.from(query.error).code;
  const answerCode = answer.error && ConnectError.from(answer.error).code;

  useEffect(() => {
    if (queryCode === Code.Unauthenticated || answerCode === Code.Unauthenticated) onUnauthenticated();
  }, [queryCode, answerCode, onUnauthenticated]);

  const mismatch = !!query.data && query.data.handoffId !== handoffId;
  const expired = useSessionInputExpired(query.data?.expiresAtMs);
  const signedOut = queryCode === Code.Unauthenticated || answerCode === Code.Unauthenticated;
  const hide =
    signedOut ||
    reviewing ||
    mismatch ||
    !!queryCode ||
    query.isPending ||
    (expired && query.data?.state === 'pending');
  const snapshot = hide ? undefined : query.data;
  const loading = !signedOut && (query.isPending || reviewing);
  const busy = loading || answer.isPending;
  const canAnswer = !!snapshot && snapshot.state === 'pending' && !expired && !busy;

  const refresh = () => {
    if (busy) return;
    answer.reset();
    reread();
  };

  const alertCode = mismatch
    ? Code.DataLoss
    : answerCode && answerCode !== Code.Unauthenticated
      ? answerCode
      : queryCode && queryCode !== Code.Unauthenticated
        ? queryCode
        : undefined;

  if (signedOut) return null;

  return (
    <section
      aria-label="Current review choice"
      aria-live="polite"
      className="bg-muted/40 grid gap-3 rounded-md border p-3"
    >
      <div className="flex flex-wrap items-center gap-2">
        <Button type="button" size="sm" variant="outline" disabled={answer.isPending} onClick={onBack}>
          Back to pending reviews
        </Button>
        <span className="text-sm font-medium">Current request</span>
        <bdi className="text-muted-foreground font-mono text-xs wrap-anywhere">{handoffId}</bdi>
        <Button type="button" size="sm" variant="outline" className="ml-auto" disabled={busy} onClick={refresh}>
          <RefreshCwIcon aria-hidden /> Refresh request
        </Button>
      </div>
      {canAnswer &&
      !alertCode &&
      unconfirmed &&
      snapshot.requestId === unconfirmed.requestId &&
      snapshot.revision === unconfirmed.revision ? (
        <p role="alert" className="text-danger-ink text-sm">
          We couldn't confirm delivery. This request is still pending. Choose again to submit a decision.
        </p>
      ) : null}
      {loading ? (
        <p role="status" className="text-sm">
          Loading review choice…
        </p>
      ) : alertCode ? (
        <p role="alert" className="text-danger-ink text-sm">
          {sessionInputFailure(alertCode)}
        </p>
      ) : expired && query.data?.state === 'pending' ? (
        <p role="status" className="text-danger-ink text-sm">
          This review choice expired. Refresh to confirm it closed.
        </p>
      ) : snapshot ? (
        <RequestBody
          key={snapshot.requestId}
          snapshot={snapshot}
          canAnswer={canAnswer}
          busy={busy}
          onAnswer={(decision) => {
            if (!canAnswer || answer.isPending) return;
            // The browser can defer the expiry timer while this tab is inactive.
            if (sessionInputExpired(snapshot.expiresAtMs, Date.now())) {
              refresh();
              return;
            }
            answer.mutate({
              ...scope,
              requestId: snapshot.requestId,
              expectedRevision: snapshot.revision,
              decision,
            });
          }}
        />
      ) : null}
    </section>
  );
}

function ReviewCountdown({ expiresAtMs }: { expiresAtMs: bigint }) {
  const now = useSessionInputNow(expiresAtMs);
  return (
    <span role="timer" aria-live="off" className="text-muted-foreground text-sm tabular-nums">
      {formatSessionInputRemaining(expiresAtMs, now)}
    </span>
  );
}

function RequestBody({
  snapshot,
  canAnswer,
  busy,
  onAnswer,
}: {
  snapshot: SessionInputView;
  canAnswer: boolean;
  busy: boolean;
  onAnswer: (decision: SessionInputDecision) => void;
}) {
  return (
    <div className="grid gap-3">
      <dl className="grid gap-3 sm:grid-cols-2">
        <div className="flex flex-col gap-1">
          <dt className="micro text-muted-foreground">Request ID</dt>
          <dd className="font-mono text-sm wrap-anywhere">
            <bdi>{snapshot.requestId}</bdi>
          </dd>
        </div>
        <div className="flex flex-col gap-1">
          <dt className="micro text-muted-foreground">Revision</dt>
          <dd className="font-mono text-sm wrap-anywhere">
            <bdi>{snapshot.revision.toString()}</bdi>
          </dd>
        </div>
        <div className="flex flex-col gap-1">
          <dt className="micro text-muted-foreground">State</dt>
          <dd>
            <Badge variant="secondary">{sessionInputStateLabels[snapshot.state]}</Badge>
          </dd>
        </div>
        <div className="flex flex-col gap-1">
          <dt className="micro text-muted-foreground">Expires</dt>
          <dd className="font-mono text-sm wrap-anywhere">
            <bdi>{formatSessionInputExpiry(snapshot.expiresAtMs)}</bdi>
          </dd>
        </div>
        {snapshot.choice ? (
          <div className="flex flex-col gap-1 sm:col-span-2">
            <dt className="micro text-muted-foreground">Recorded choice</dt>
            <dd>
              <Badge variant="outline">{sessionInputChoiceLabels[snapshot.choice]}</Badge>
            </dd>
          </div>
        ) : null}
      </dl>
      {snapshot.state === 'pending' ? (
        <div className="grid gap-3 rounded-md border border-dashed p-3">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <p className="text-sm font-medium">{sessionInputQuestion}</p>
            <ReviewCountdown expiresAtMs={snapshot.expiresAtMs} />
          </div>
          <div role="group" aria-label={sessionInputQuestion} className="flex flex-wrap gap-2">
            {sessionInputDecisions.map((decision) => (
              <Button
                key={decision}
                type="button"
                variant={decision === 'decline' ? 'outline' : 'default'}
                disabled={!canAnswer}
                aria-busy={busy}
                onClick={() => onAnswer(decision)}
              >
                {sessionInputDecisionLabels[decision]}
              </Button>
            ))}
          </div>
        </div>
      ) : snapshot.state === 'answered' && snapshot.choice ? (
        <p role="status" className="text-sm">
          Answered with {sessionInputChoiceLabels[snapshot.choice]}.
        </p>
      ) : (
        <p role="status" className="text-sm">
          This request is {sessionInputStateLabels[snapshot.state].toLowerCase()} and cannot be answered.
        </p>
      )}
    </div>
  );
}
