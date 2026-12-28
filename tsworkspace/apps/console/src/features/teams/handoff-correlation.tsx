import { CornerUpLeftIcon, MessagesSquareIcon, ReplyIcon } from 'lucide-react';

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

function RelatedButton({
  entry,
  role,
  showWork,
  onSelect,
}: {
  entry: HandoffEntry;
  role: 'original request' | 'reply';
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
        {role === 'original request' ? (
          <CornerUpLeftIcon aria-hidden className="text-muted-foreground size-3 shrink-0" />
        ) : (
          <ReplyIcon aria-hidden className="text-muted-foreground size-3 shrink-0" />
        )}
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
  const heading = correlation.kind === 'reply' ? 'Original request' : 'Correlated replies';

  return (
    <section aria-label="Correlated handoff exchange" className="bg-muted/25 grid gap-2 rounded-md border px-3 py-2">
      <div className="flex flex-wrap items-center gap-2">
        <MessagesSquareIcon aria-hidden className="text-primary-ink size-3.5 shrink-0" />
        <h4 className="text-sm font-medium">{heading}</h4>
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
        <ul className="grid gap-1.5">
          {correlation.related.map((entry) => (
            <li key={entry.handoffId} className="min-w-0">
              <RelatedButton
                entry={entry}
                showWork={workEntries.includes(entry)}
                role={correlation.kind === 'reply' ? 'original request' : 'reply'}
                onSelect={onSelect}
              />
            </li>
          ))}
        </ul>
      )}
    </section>
  );
}
