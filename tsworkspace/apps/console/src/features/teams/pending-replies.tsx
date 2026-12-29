import { ArrowRightIcon, ReplyIcon } from 'lucide-react';
import { useMemo } from 'react';

import { Badge } from '@/components/ui/badge';

import { handoffStatusLabel, type HandoffEntry } from './activity-client';
import { pendingReplies } from './handoff-exchanges';

/** Hard cap so dense Teams stay compact beside Observed paths. */
export const MAX_VISIBLE_PENDING_REPLIES = 5;

function reservationLabel(entry: HandoffEntry): string | undefined {
  if (entry.reservedTurns === undefined || entry.turnLimit === undefined) return undefined;
  return `Automatic turns reserved · ${entry.reservedTurns} of ${entry.turnLimit}`;
}

export function PendingReplies({
  entries,
  selectedId,
  onSelect,
}: {
  entries: readonly HandoffEntry[];
  selectedId?: string;
  onSelect: (handoffId: string) => void;
}) {
  const pending = useMemo(() => pendingReplies(entries), [entries]);
  if (!pending.length) return null;

  const visible = pending.slice(0, MAX_VISIBLE_PENDING_REPLIES);
  const hidden = pending.length - visible.length;

  return (
    <section aria-label="Pending replies" className="border-border bg-muted/25 border-b px-4 py-3">
      <div className="mb-2 flex flex-wrap items-center gap-2">
        <ReplyIcon aria-hidden className="text-primary-ink size-3.5 shrink-0" />
        <h3 className="text-sm font-medium">Pending replies</h3>
        <Badge variant="secondary">{pending.length}</Badge>
        <span className="text-muted-foreground text-xs">
          Replies awaiting acknowledgment with the original request on this page. Select a reply to see its history.
        </span>
      </div>
      <ul className="grid gap-1.5 sm:grid-cols-2">
        {visible.map((reply) => {
          const selected = selectedId === reply.handoffId;
          const status = handoffStatusLabel(reply.status);
          const reservation = reservationLabel(reply);
          const label = [
            'Reply',
            `${reply.senderAgentId} to ${reply.recipientAgentId}`,
            status,
            reservation,
            reply.handoffId,
          ]
            .filter(Boolean)
            .join(', ');
          return (
            <li key={reply.handoffId} className="min-w-0">
              <button
                type="button"
                aria-label={label}
                aria-pressed={selected}
                onClick={() => onSelect(reply.handoffId)}
                className="border-border bg-card hover:bg-muted/60 focus-visible:ring-ring aria-pressed:border-primary/50 aria-pressed:bg-primary/8 grid w-full cursor-pointer gap-1.5 rounded-lg border px-3 py-2 text-left shadow-[inset_0_1px_0_0_var(--highlight)] transition-colors focus-visible:ring-2 focus-visible:outline-none"
              >
                <span className="flex min-w-0 flex-wrap items-center gap-1.5 font-mono text-xs">
                  <bdi className="max-w-full wrap-anywhere">{reply.senderAgentId}</bdi>
                  <ArrowRightIcon aria-hidden className="text-muted-foreground size-3 shrink-0" />
                  <bdi className="max-w-full wrap-anywhere">{reply.recipientAgentId}</bdi>
                </span>
                <span className="flex flex-wrap items-center gap-2">
                  <Badge variant="secondary">{status}</Badge>
                  <bdi className="text-muted-foreground font-mono text-xs wrap-anywhere">ID {reply.handoffId}</bdi>
                  {reservation && (
                    <span aria-label="Automatic turns reserved" className="text-muted-foreground text-xs">
                      {reservation}
                    </span>
                  )}
                </span>
              </button>
            </li>
          );
        })}
      </ul>
      {hidden > 0 && (
        <p className="text-muted-foreground mt-2 text-xs" role="note">
          Showing the {visible.length} most recent pending replies out of {pending.length}.
        </p>
      )}
    </section>
  );
}
