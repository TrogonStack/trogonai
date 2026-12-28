import { CornerUpLeftIcon, ForwardIcon, MessagesSquareIcon, ReplyIcon } from 'lucide-react';

import { Badge } from '@/components/ui/badge';

import { automaticWorkLabels, type HandoffEntry } from './activity-client';

function inverseAgents(a: HandoffEntry, b: HandoffEntry) {
  return a.senderAgentId === b.recipientAgentId && a.recipientAgentId === b.senderAgentId;
}

/** Exact replyTo + inverse sender/recipient only. Never uses timestamps. */
export function correlatedFor(selected: HandoffEntry, entries: readonly HandoffEntry[]) {
  if (selected.replyTo) {
    const parent = entries.find((entry) => entry.handoffId === selected.replyTo && inverseAgents(selected, entry));
    return {
      kind: 'reply' as const,
      related: parent ? [parent] : [],
      missingParent: !parent,
    };
  }
  return {
    kind: 'original' as const,
    related: entries.filter((entry) => entry.replyTo === selected.handoffId && inverseAgents(selected, entry)),
    missingParent: false,
  };
}

/**
 * Exact forwardedFrom + lead match only: forward is an original, parent is a reply,
 * and the forward sender is the reply recipient. Never uses timestamps.
 */
export function forwardedFor(selected: HandoffEntry, entries: readonly HandoffEntry[]) {
  if (selected.forwardedFrom && !selected.replyTo) {
    const previous = entries.find(
      (entry) =>
        entry.handoffId === selected.forwardedFrom &&
        !!entry.replyTo &&
        selected.senderAgentId === entry.recipientAgentId,
    );
    return {
      kind: 'forward' as const,
      related: previous ? [previous] : [],
      missingPrevious: !previous,
    };
  }
  if (selected.replyTo) {
    return {
      kind: 'prior' as const,
      related: entries.filter(
        (entry) =>
          !entry.replyTo &&
          entry.forwardedFrom === selected.handoffId &&
          entry.senderAgentId === selected.recipientAgentId,
      ),
      missingPrevious: false,
    };
  }
  return { kind: 'none' as const, related: [] as HandoffEntry[], missingPrevious: false };
}

type RelatedRole = 'original request' | 'reply' | 'previous reply' | 'forwarded request';

function RoleIcon({ role }: { role: RelatedRole }) {
  switch (role) {
    case 'original request':
      return <CornerUpLeftIcon aria-hidden className="text-muted-foreground size-3 shrink-0" />;
    case 'forwarded request':
      return <ForwardIcon aria-hidden className="text-muted-foreground size-3 shrink-0" />;
    case 'previous reply':
    case 'reply':
      return <ReplyIcon aria-hidden className="text-muted-foreground size-3 shrink-0" />;
    default: {
      const _exhaustive: never = role;
      return _exhaustive;
    }
  }
}

function RelatedButton({
  entry,
  role,
  showWork,
  onSelect,
}: {
  entry: HandoffEntry;
  role: RelatedRole;
  showWork: boolean;
  onSelect: (handoffId: string) => void;
}) {
  const work = showWork && entry.automaticTaskId ? entry.automaticWorkStatus : undefined;
  const status = entry.status === 'awaiting_review' ? 'Awaiting a second administrator' : entry.status;
  const label = [
    role,
    entry.handoffId,
    status,
    work ? automaticWorkLabels[work] : undefined,
    `${entry.senderAgentId} to ${entry.recipientAgentId}`,
  ]
    .filter(Boolean)
    .join(', ');
  return (
    <button
      type="button"
      aria-label={label}
      onClick={() => onSelect(entry.handoffId)}
      className="border-border bg-card hover:bg-muted/60 focus-visible:ring-ring grid w-full cursor-pointer gap-1 rounded-md border px-2.5 py-1.5 text-left shadow-[inset_0_1px_0_0_var(--highlight)] transition-colors focus-visible:ring-2 focus-visible:outline-none"
    >
      <span className="flex min-w-0 flex-wrap items-center gap-1.5">
        <RoleIcon role={role} />
        <bdi className="font-mono text-xs wrap-anywhere">{entry.handoffId}</bdi>
        <Badge variant="secondary">{status}</Badge>
        {work && (
          <Badge variant="outline" aria-label="Automatic work status">
            {automaticWorkLabels[work]}
          </Badge>
        )}
      </span>
      <span className="text-muted-foreground font-mono text-[0.7rem] wrap-anywhere">
        <bdi>{entry.senderAgentId}</bdi>
        {' → '}
        <bdi>{entry.recipientAgentId}</bdi>
      </span>
    </button>
  );
}

function RelatedList({
  entries,
  role,
  workEntries,
  onSelect,
}: {
  entries: readonly HandoffEntry[];
  role: RelatedRole;
  workEntries: readonly HandoffEntry[];
  onSelect: (handoffId: string) => void;
}) {
  return (
    <ul className="grid gap-1.5">
      {entries.map((entry) => (
        <li key={entry.handoffId} className="min-w-0">
          <RelatedButton entry={entry} showWork={workEntries.includes(entry)} role={role} onSelect={onSelect} />
        </li>
      ))}
    </ul>
  );
}

export function HandoffCorrelation({
  selected,
  entries,
  workEntries = [],
  onSelect,
}: {
  selected: HandoffEntry;
  entries: readonly HandoffEntry[];
  workEntries?: readonly HandoffEntry[];
  onSelect: (handoffId: string) => void;
}) {
  const correlation = correlatedFor(selected, entries);
  const forward = forwardedFor(selected, entries);
  const replyHeading = correlation.kind === 'reply' ? 'Original request' : 'Correlated replies';
  const showForward = forward.kind === 'forward' || (forward.kind === 'prior' && forward.related.length > 0);
  const forwardHeading = forward.kind === 'forward' ? 'Previous reply' : 'Forwarded requests';

  return (
    <section aria-label="Correlated handoff exchange" className="bg-muted/25 grid gap-2 rounded-md border px-3 py-2">
      <div className="grid gap-2">
        <div className="flex flex-wrap items-center gap-2">
          <MessagesSquareIcon aria-hidden className="text-primary-ink size-3.5 shrink-0" />
          <h4 className="text-sm font-medium">{replyHeading}</h4>
          {correlation.kind === 'original' && correlation.related.length > 0 && (
            <Badge variant="secondary">{correlation.related.length}</Badge>
          )}
        </div>
        {correlation.kind === 'reply' && correlation.missingParent ? (
          <p className="text-muted-foreground text-xs" role="status">
            Original request is not on this activity page.
          </p>
        ) : correlation.kind === 'original' && correlation.related.length === 0 ? (
          <p className="text-muted-foreground text-xs" role="status">
            No correlated replies on this activity page.
          </p>
        ) : (
          <RelatedList
            entries={correlation.related}
            role={correlation.kind === 'reply' ? 'original request' : 'reply'}
            workEntries={workEntries}
            onSelect={onSelect}
          />
        )}
      </div>
      {showForward && (
        <div className="grid gap-2">
          <div className="flex flex-wrap items-center gap-2">
            <ForwardIcon aria-hidden className="text-primary-ink size-3.5 shrink-0" />
            <h4 className="text-sm font-medium">{forwardHeading}</h4>
            {forward.kind === 'prior' && forward.related.length > 0 && (
              <Badge variant="secondary">{forward.related.length}</Badge>
            )}
          </div>
          {forward.kind === 'forward' && forward.missingPrevious ? (
            <p className="text-muted-foreground text-xs" role="status">
              Previous reply is not on this activity page.
            </p>
          ) : (
            <RelatedList
              entries={forward.related}
              role={forward.kind === 'forward' ? 'previous reply' : 'forwarded request'}
              workEntries={workEntries}
              onSelect={onSelect}
            />
          )}
        </div>
      )}
    </section>
  );
}
