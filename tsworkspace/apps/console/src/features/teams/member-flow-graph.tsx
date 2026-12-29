import { ArrowRightIcon } from 'lucide-react';
import { useState } from 'react';

import { NativeSelect } from '@/components/field';
import { cn } from '@/lib/utils';

import { handoffStatusLabel, type AgentPresence, type HandoffEntry } from './activity-client';
import { memberFlow, type FlowEdge } from './member-flow';
import { MemberFlowOutlet } from './member-flow-detail';
import { availabilityLabel, conditionLabel, useLivePresence } from './use-live-presence';

type Props = {
  memberIds: readonly string[];
  agents: readonly AgentPresence[];
  entries: readonly HandoffEntry[];
  selectedId?: string;
  onSelect: (id: string) => void;
};

function Connections({
  edges,
  hidden,
  direction,
  selectedId,
  onSelect,
}: Pick<Props, 'selectedId' | 'onSelect'> & {
  edges: FlowEdge[];
  hidden: number;
  direction: 'Incoming' | 'Outgoing';
}) {
  const incoming = direction === 'Incoming';
  return (
    <div className="grid min-w-0 gap-1.5">
      <h4 className="text-muted-foreground text-xs font-medium">
        {direction} · {edges.length + hidden}
      </h4>
      {edges.length === 0 && <p className="text-muted-foreground text-xs">None on this page</p>}
      {edges.map(({ peerId, latest, count }) => (
        <div key={peerId} className="flex min-w-0 items-center">
          <button
            type="button"
            aria-label={`Inspect latest ${direction.toLowerCase()} handoff ${incoming ? 'from' : 'to'} ${peerId}, ${count} total, ${handoffStatusLabel(latest.status)}`}
            aria-pressed={selectedId === latest.handoffId}
            onClick={() => onSelect(latest.handoffId)}
            className="bg-card hover:bg-muted focus-visible:ring-ring aria-pressed:border-primary grid min-w-0 flex-1 cursor-pointer gap-1 rounded-lg border p-2 text-left text-xs focus-visible:ring-2"
          >
            <bdi className="font-mono wrap-anywhere">{peerId}</bdi>
            <span className="text-muted-foreground wrap-anywhere">
              {count} · {handoffStatusLabel(latest.status)}
            </span>
          </button>
          <ArrowRightIcon
            aria-hidden
            className={cn('text-primary-ink hidden size-5 shrink-0 sm:block', !incoming && 'order-first')}
          />
        </div>
      ))}
      {hidden > 0 && <p className="text-muted-foreground text-xs">{hidden} older paths omitted</p>}
    </div>
  );
}

export function MemberFlowGraph({ memberIds, agents, entries, selectedId, onSelect }: Props) {
  const [selected, setSelected] = useState(() => entries[0]?.senderAgentId ?? memberIds[0]);
  const focus = selected && memberIds.includes(selected) ? selected : memberIds[0];
  const presence = useLivePresence(agents.filter((agent) => agent.agentId === focus));
  if (!focus) return null;
  const flow = memberFlow(entries, memberIds, focus);
  const labels = new Map<string, number>();
  for (const { live } of presence) {
    const label = live.condition ? conditionLabel[live.condition] : availabilityLabel[live.availability];
    labels.set(label, (labels.get(label) ?? 0) + 1);
  }

  return (
    <section aria-label="Member flow" className="grid gap-3">
      <p className="text-muted-foreground text-xs">
        Select a path to open its latest handoff on this page. Saved routes and channel activity appear when available.
      </p>
      <div className="grid min-w-0 items-center gap-3 sm:grid-cols-3 sm:gap-0">
        <Connections
          direction="Incoming"
          edges={flow.incoming}
          hidden={flow.hiddenIncoming}
          selectedId={selectedId}
          onSelect={onSelect}
        />
        <div className="border-primary/30 bg-primary/5 order-first grid min-w-0 gap-2 rounded-xl border p-3 sm:order-none">
          <NativeSelect
            label="Focus member"
            value={focus}
            onChange={setSelected}
            options={memberIds.map((id) => ({ value: id, label: id }))}
          />
          <bdi className="font-mono text-xs wrap-anywhere">{focus}</bdi>
          <div className="text-muted-foreground flex flex-wrap gap-2 text-xs">
            {labels.size
              ? [...labels].map(([label, count]) => (
                  <span key={label}>
                    {label}
                    {count > 1 && ` × ${count}`}
                  </span>
                ))
              : 'No Session observed'}
          </div>
          <MemberFlowOutlet focus={focus} />
        </div>
        <Connections
          direction="Outgoing"
          edges={flow.outgoing}
          hidden={flow.hiddenOutgoing}
          selectedId={selectedId}
          onSelect={onSelect}
        />
      </div>
    </section>
  );
}
