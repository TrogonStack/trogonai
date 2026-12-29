import { ArrowRightIcon, GitBranchIcon } from 'lucide-react';
import { useMemo, useState } from 'react';

import { Badge } from '@/components/ui/badge';
import { Segmented } from '@/components/ui/segmented';

import { handoffStatusLabel, type AgentPresence, type HandoffEntry } from './activity-client';
import { MemberFlowGraph } from './member-flow-graph';

/** Hard cap on directed pair rows so the panel stays compact under dense activity. */
export const MAX_VISIBLE_HANDOFF_PATHS = 8;

// Preserve the server's handoff order when two acceptances share a timestamp.
// Control revisions belong to individual handoffs and cannot order a pair.
function summarize(entries: readonly HandoffEntry[]) {
  const paths = new Map<string, { key: string; count: number; latest: HandoffEntry }>();
  for (const entry of entries) {
    const key = JSON.stringify([entry.senderAgentId, entry.recipientAgentId]);
    const current = paths.get(key);
    if (!current) paths.set(key, { key, count: 1, latest: entry });
    else {
      current.count += 1;
      if (entry.timestampMs > current.latest.timestampMs) current.latest = entry;
    }
  }
  return [...paths.values()].sort((a, b) => Number(b.latest.timestampMs - a.latest.timestampMs));
}

export function HandoffPaths({
  entries,
  memberIds,
  agents = [],
  selectedId,
  onSelect,
}: {
  entries: readonly HandoffEntry[];
  memberIds?: readonly string[];
  agents?: readonly AgentPresence[];
  selectedId?: string;
  onSelect: (handoffId: string) => void;
}) {
  const paths = useMemo(() => summarize(entries), [entries]);
  const [view, setView] = useState<'pairs' | 'member'>('pairs');
  if (!paths.length && !memberIds?.length) return null;
  const byMember = view === 'member' && !!memberIds?.length;

  const visible = paths.slice(0, MAX_VISIBLE_HANDOFF_PATHS);
  const hidden = paths.length - visible.length;
  const peak = Math.max(...visible.map((path) => path.count));

  return (
    <section aria-label="Handoff paths" className="border-border bg-muted/25 border-b px-4 py-3">
      <div className="mb-2 flex flex-wrap items-center gap-2">
        <GitBranchIcon aria-hidden className="text-primary-ink size-3.5 shrink-0" />
        <h3 className="text-sm font-medium">Observed paths</h3>
        <Badge variant="secondary">{paths.length}</Badge>
        {!!memberIds?.length && (
          <Segmented
            label="Path view"
            size="sm"
            className="ml-auto"
            value={view}
            onChange={setView}
            options={[
              { value: 'pairs', label: 'Pairs' },
              { value: 'member', label: 'Member graph' },
            ]}
          />
        )}
      </div>
      {byMember ? (
        <MemberFlowGraph
          memberIds={memberIds}
          agents={agents}
          entries={entries}
          selectedId={selectedId}
          onSelect={onSelect}
        />
      ) : (
        paths.length > 0 && (
          <>
            <p className="text-muted-foreground mb-2 text-xs">Select a pair to inspect its latest handoff</p>
            <ul className="grid gap-1.5 sm:grid-cols-2">
              {visible.map((path) => {
                const selected = selectedId === path.latest.handoffId;
                const width = (path.count / peak) * 40;
                const status = handoffStatusLabel(path.latest.status);
                const label = `${path.latest.senderAgentId} to ${path.latest.recipientAgentId}, ${path.count} exchange${
                  path.count === 1 ? '' : 's'
                }, latest ${status}`;
                return (
                  <li key={path.key} className="min-w-0">
                    <button
                      type="button"
                      aria-label={label}
                      aria-pressed={selected}
                      onClick={() => onSelect(path.latest.handoffId)}
                      className="border-border bg-card hover:bg-muted/60 focus-visible:ring-ring aria-pressed:border-primary/50 aria-pressed:bg-primary/8 grid w-full cursor-pointer gap-1.5 rounded-lg border px-3 py-2 text-left shadow-[inset_0_1px_0_0_var(--highlight)] transition-colors focus-visible:ring-2 focus-visible:outline-none"
                    >
                      <span className="flex min-w-0 flex-wrap items-center gap-1.5 font-mono text-xs">
                        <bdi className="max-w-full wrap-anywhere">{path.latest.senderAgentId}</bdi>
                        <ArrowRightIcon aria-hidden className="text-muted-foreground size-3 shrink-0" />
                        <bdi className="max-w-full wrap-anywhere">{path.latest.recipientAgentId}</bdi>
                      </span>
                      <span className="flex flex-wrap items-center gap-2">
                        <Badge variant="outline">{path.count}</Badge>
                        <Badge variant="secondary">{status}</Badge>
                        <span
                          aria-hidden
                          className="bg-primary/20 ml-auto h-1.5 min-w-3 rounded-full"
                          style={{ width: `${width}%` }}
                        />
                      </span>
                    </button>
                  </li>
                );
              })}
            </ul>
            {hidden > 0 && (
              <p className="text-muted-foreground mt-2 text-xs" role="note">
                Showing the {visible.length} most recent paths out of {paths.length}.
              </p>
            )}
          </>
        )
      )}
    </section>
  );
}
