import { Code, ConnectError } from '@connectrpc/connect';
import { useEffect, useId, useRef, useState } from 'react';

import { Button } from '@/components/ui/button';

import type { HandoffEntry } from './activity-client';
import type { SessionInputClient, SessionInputView } from './session-input-client';
import { formatSessionInputRemaining, sessionInputExpired, useSessionInputNow } from './session-input-display';

const concurrency = 3;
const scanLimit = 100;

type Match = Pick<SessionInputView, 'handoffId' | 'expiresAtMs'>;

type Props = {
  projectId: string;
  teamId: string;
  choices: readonly HandoffEntry[];
  client: SessionInputClient;
  onOpen: (handoffId: string) => void;
  onUnauthenticated: () => void;
};

function compareMatches(a: Match, b: Match): number {
  if (a.expiresAtMs !== b.expiresAtMs) return a.expiresAtMs < b.expiresAtMs ? -1 : 1;
  return a.handoffId < b.handoffId ? -1 : a.handoffId > b.handoffId ? 1 : 0;
}

export function PendingSessionReviews({ projectId, teamId, choices, client, onOpen, onUnauthenticated }: Props) {
  const active = useRef<AbortController | null>(null);
  const [status, setStatus] = useState<'idle' | 'checking' | 'complete' | 'incomplete'>('idle');
  const [matches, setMatches] = useState<Match[]>([]);
  const eligible = new Map(choices.map((entry) => [entry.handoffId, entry]));
  const visible = matches.flatMap(({ handoffId, expiresAtMs }) => {
    const entry = eligible.get(handoffId);
    return entry ? [{ entry, expiresAtMs }] : [];
  });
  const earliest = matches[0]?.expiresAtMs;
  const nowMs = useSessionInputNow(earliest);
  const expired = earliest !== undefined && sessionInputExpired(earliest, nowMs);

  useEffect(() => () => active.current?.abort(), []);
  useEffect(() => {
    if (expired)
      setMatches((current) => current.filter((match) => !sessionInputExpired(match.expiresAtMs, Date.now())));
  }, [expired, earliest]);

  function cancel() {
    active.current?.abort();
    active.current = null;
    setStatus('idle');
    setMatches([]);
  }

  async function findPending() {
    if (active.current) return;
    const controller = new AbortController();
    const { signal } = controller;
    active.current = controller;
    setMatches([]);
    setStatus('checking');
    const queue = choices.slice(0, scanLimit).values();
    let incomplete = choices.length > scanLimit;

    // Show each match immediately so a slow read cannot consume another review's deadline.
    async function worker() {
      for (const { handoffId } of queue) {
        if (signal.aborted) return;
        try {
          const view = await client.getSessionInput({ projectId, teamId, handoffId, signal });
          if (signal.aborted) return;
          if (view.handoffId !== handoffId) {
            incomplete = true;
          } else if (view.state === 'pending' && !sessionInputExpired(view.expiresAtMs, Date.now())) {
            const match = { handoffId, expiresAtMs: view.expiresAtMs };
            setMatches((current) => [...current, match].sort(compareMatches));
          }
        } catch (error) {
          if (signal.aborted) return;
          const code = ConnectError.from(error).code;
          if (code === Code.Unauthenticated) {
            cancel();
            onUnauthenticated();
            return;
          }
          if (code !== Code.NotFound && code !== Code.PermissionDenied) incomplete = true;
        }
      }
    }

    await Promise.all(Array.from({ length: concurrency }, worker));
    if (signal.aborted) return;
    active.current = null;
    setStatus(incomplete ? 'incomplete' : 'complete');
  }

  return (
    <section aria-label="Pending session reviews" className="grid justify-items-start gap-2">
      {status === 'checking' ? (
        <Button type="button" variant="ghost" onClick={cancel}>
          Cancel search
        </Button>
      ) : (
        <Button type="button" variant="outline" onClick={() => void findPending()}>
          Find pending reviews
        </Button>
      )}
      <p role="status" className="text-muted-foreground text-sm">
        {status === 'idle' && 'Check eligible handoffs on this page for a review you can answer.'}
        {status === 'checking' && 'Looking for pending reviews…'}
        {status === 'incomplete' && 'Could not check every handoff. Try again or load a handoff directly.'}
        {status === 'complete' &&
          (visible.length
            ? `Pending reviews on this page: ${visible.length}`
            : 'No pending reviews found on this page.')}
      </p>
      {visible.map(({ entry, expiresAtMs }) => (
        <PendingReview
          key={entry.handoffId}
          entry={entry}
          expiresAtMs={expiresAtMs}
          nowMs={nowMs}
          onOpen={(handoffId) => {
            cancel();
            onOpen(handoffId);
          }}
        />
      ))}
    </section>
  );
}

type PendingReviewProps = {
  entry: HandoffEntry;
  expiresAtMs: bigint;
  nowMs: number;
  onOpen: Props['onOpen'];
};

function PendingReview({ entry, expiresAtMs, nowMs, onOpen }: PendingReviewProps) {
  const { handoffId, senderAgentId, recipientAgentId } = entry;
  const agentsId = useId();
  const deadlineId = useId();
  return (
    <div className="grid max-w-full justify-items-start gap-1">
      <p id={agentsId} className="text-muted-foreground font-mono text-xs wrap-anywhere">
        <bdi>{senderAgentId}</bdi>
        {' → '}
        <bdi>{recipientAgentId}</bdi>
      </p>
      <div className="flex max-w-full flex-wrap items-center gap-2">
        <Button
          type="button"
          variant="outline"
          size="sm"
          className="h-auto max-w-full wrap-anywhere whitespace-normal"
          aria-describedby={`${agentsId} ${deadlineId}`}
          onClick={() => {
            if (!sessionInputExpired(expiresAtMs, Date.now())) {
              onOpen(handoffId);
            }
          }}
        >
          Open review for {handoffId}
        </Button>
        <p id={deadlineId} className="text-muted-foreground text-sm tabular-nums">
          {formatSessionInputRemaining(expiresAtMs, nowMs)}
        </p>
      </div>
    </div>
  );
}
