import { NetworkIcon } from 'lucide-react';
import { useMemo, useState } from 'react';

import { Badge } from '@/components/ui/badge';

import type { AgentPresence, HandoffEntry } from './activity-client';
import { HandoffPaths } from './handoff-paths';
import { availabilityLabel, liveFields, usePresenceClock } from './presence-display';

export const MAX_VISIBLE_TOPOLOGY_MEMBERS = 16;

function currentMembers(memberIds: readonly string[]) {
  return [...new Set(memberIds.filter((id) => id.trim().length > 0))].sort();
}

export function authorizedRelationships(memberIds: readonly string[], entries: readonly HandoffEntry[]) {
  const members = new Set(currentMembers(memberIds));
  return entries.filter(
    ({ senderAgentId, recipientAgentId }) =>
      senderAgentId !== recipientAgentId && members.has(senderAgentId) && members.has(recipientAgentId),
  );
}

export function AuthorizedTopology({
  memberIds,
  agents,
  entries,
  selectedId,
  onSelect,
}: {
  memberIds: readonly string[];
  agents: readonly AgentPresence[];
  entries: readonly HandoffEntry[];
  selectedId?: string;
  onSelect: (handoffId: string) => void;
}) {
  const members = useMemo(() => currentMembers(memberIds), [memberIds]);
  const relationships = useMemo(() => authorizedRelationships(members, entries), [members, entries]);
  const [filter, setFilter] = useState<string>();
  const [expanded, setExpanded] = useState(false);
  const now = usePresenceClock(agents);
  const visibleMembers = expanded ? members : members.slice(0, MAX_VISIBLE_TOPOLOGY_MEMBERS);
  const active = filter && visibleMembers.includes(filter) ? filter : undefined;
  const paths = active
    ? relationships.filter((item) => item.senderAgentId === active || item.recipientAgentId === active)
    : relationships;

  return (
    <section aria-label="Team exchanges" className="border-border bg-muted/25 border-b">
      <div className="grid gap-2 px-4 py-3">
        <div className="flex flex-wrap items-center gap-2">
          <NetworkIcon aria-hidden className="text-primary-ink size-3.5 shrink-0" />
          <h3 className="text-sm font-medium">Team exchanges</h3>
          <Badge variant="secondary">{members.length} members</Badge>
          {members.length > 0 && (
            <span className="text-muted-foreground text-xs">
              Select a member to filter paths on this page. Each badge shows a Session status.
            </span>
          )}
        </div>
        {members.length === 0 ? (
          <p role="status" className="text-muted-foreground text-xs">
            No current Team members.
          </p>
        ) : (
          <ul aria-label="Current members" className="flex flex-wrap gap-1.5">
            {visibleMembers.map((id) => {
              const labels = agents
                .filter((agent) => agent.agentId === id)
                .map((agent) => availabilityLabel[liveFields(agent, now).availability]);
              return (
                <li key={id} className="max-w-full min-w-0">
                  <button
                    type="button"
                    aria-pressed={active === id}
                    aria-label={`${id}, ${labels.join(', ') || 'not observed'}`}
                    onClick={() => setFilter(active === id ? undefined : id)}
                    className="border-border bg-card hover:bg-muted/60 focus-visible:ring-ring aria-pressed:border-primary/50 aria-pressed:bg-primary/8 flex max-w-full flex-wrap items-center gap-1.5 rounded-md border px-2 py-1 focus-visible:ring-2"
                  >
                    <bdi className="font-mono text-xs wrap-anywhere">{id}</bdi>
                    {labels.length ? (
                      labels.map((label, index) => (
                        <Badge key={index} variant="outline">
                          {label}
                        </Badge>
                      ))
                    ) : (
                      <Badge variant="secondary">Not observed</Badge>
                    )}
                  </button>
                </li>
              );
            })}
          </ul>
        )}
        {members.length > MAX_VISIBLE_TOPOLOGY_MEMBERS && (
          <button
            type="button"
            className="text-primary-ink justify-self-start text-xs underline"
            aria-expanded={expanded}
            onClick={() => {
              setFilter(undefined);
              setExpanded(!expanded);
            }}
          >
            {expanded ? 'Show fewer members' : `Show all ${members.length} members`}
          </button>
        )}
        {members.length > 0 && !paths.length && (
          <p role="status" className="text-muted-foreground text-xs">
            {active
              ? 'No handoffs for this member on this page.'
              : 'No handoff exchanges among current members on this page.'}
          </p>
        )}
      </div>
      <HandoffPaths entries={paths} selectedId={selectedId} onSelect={onSelect} />
    </section>
  );
}
