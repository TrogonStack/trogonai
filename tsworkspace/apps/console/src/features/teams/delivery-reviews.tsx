import { ArrowRightIcon, ShieldCheckIcon } from 'lucide-react';
import { useState } from 'react';

import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';

import { handoffStatusLabel, type HandoffEntry } from './activity-client';

/** Hard cap so dense Teams stay compact beside Observed paths. */
export const MAX_VISIBLE_DELIVERY_REVIEWS = 8;

export function DeliveryReviews({
  entries,
  selectedId,
  onSelect,
}: {
  entries: readonly HandoffEntry[];
  selectedId?: string;
  onSelect: (handoffId: string) => void;
}) {
  const [expanded, setExpanded] = useState(false);
  const pending = entries.filter((entry) => entry.status === 'awaiting_review');
  if (!pending.length) return null;

  const visible = expanded ? pending : pending.slice(0, MAX_VISIBLE_DELIVERY_REVIEWS);

  return (
    <section aria-label="Delivery reviews" className="border-border bg-muted/25 border-b px-4 py-3">
      <div className="mb-2 flex flex-wrap items-center gap-2">
        <ShieldCheckIcon aria-hidden className="text-primary-ink size-3.5 shrink-0" />
        <h3 className="text-sm font-medium">Delivery reviews</h3>
        <Badge variant="secondary">{pending.length}</Badge>
        <span className="text-muted-foreground text-xs">
          Pending on this page. Approval requires another Project administrator and only releases delivery.
        </span>
      </div>
      <ul className="grid gap-1.5 sm:grid-cols-2">
        {visible.map((entry) => {
          const selected = selectedId === entry.handoffId;
          const status = handoffStatusLabel(entry.status);
          const label = `${entry.senderAgentId} to ${entry.recipientAgentId}, ${status}, ${entry.handoffId}`;
          return (
            <li key={entry.handoffId} className="min-w-0">
              <button
                type="button"
                aria-label={label}
                aria-pressed={selected}
                onClick={() => onSelect(entry.handoffId)}
                className="border-border bg-card hover:bg-muted/60 focus-visible:ring-ring aria-pressed:border-primary/50 aria-pressed:bg-primary/8 grid w-full cursor-pointer gap-1.5 rounded-lg border px-3 py-2 text-left shadow-[inset_0_1px_0_0_var(--highlight)] transition-colors focus-visible:ring-2 focus-visible:outline-none"
              >
                <span className="flex min-w-0 flex-wrap items-center gap-1.5 font-mono text-xs">
                  <bdi className="max-w-full wrap-anywhere">{entry.senderAgentId}</bdi>
                  <ArrowRightIcon aria-hidden className="text-muted-foreground size-3 shrink-0" />
                  <bdi className="max-w-full wrap-anywhere">{entry.recipientAgentId}</bdi>
                </span>
                <span className="flex flex-wrap items-center gap-2">
                  <bdi className="text-muted-foreground font-mono text-xs wrap-anywhere">ID {entry.handoffId}</bdi>
                </span>
              </button>
            </li>
          );
        })}
      </ul>
      {pending.length > MAX_VISIBLE_DELIVERY_REVIEWS && (
        <Button
          type="button"
          variant="outline"
          size="sm"
          className="mt-2"
          aria-expanded={expanded}
          onClick={() => setExpanded((current) => !current)}
        >
          {expanded ? 'Show fewer reviews' : `Show all ${pending.length} reviews on this page`}
        </Button>
      )}
    </section>
  );
}
