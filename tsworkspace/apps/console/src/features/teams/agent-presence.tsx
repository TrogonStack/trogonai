import { MessageCircleQuestionIcon } from 'lucide-react';
import { useEffect, useState } from 'react';

import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { cn } from '@/lib/utils';

import type { AgentPresence } from './activity-client';
import { AgentGrantInspection } from './agent-grant-inspection';
import type { RoleGrantClient } from './role-grant-client';
import { availabilityLabel, conditionLabel, useLivePresence, type LivePresence } from './use-live-presence';

type GrantAccess = {
  tag: string;
  projectId: string;
  teamId: string;
  client: RoleGrantClient;
  memberIds?: readonly string[];
  onUnauthenticated: () => void;
};

type HumanWait = 'approval' | 'input';
type WaitFilter = 'all' | HumanWait;

const wakeLabel = {
  on_user_prompt: 'On user prompt',
  autonomous_idle_wake: 'Autonomous idle wake',
  private_role_worker: 'Private role worker',
};

function humanWait(condition: AgentPresence['condition']): HumanWait | undefined {
  return condition === 'approval' || condition === 'input' ? condition : undefined;
}

function advertisedTerms(agent: AgentPresence, live: LivePresence): { roleId: string; maxBudget: bigint } | undefined {
  if (
    live.deliveryCapability !== 'private_role_worker' ||
    live.availability !== 'ready' ||
    live.condition ||
    agent.historyCapacity === 'exhausted' ||
    agent.privateRoleId === undefined ||
    agent.privateMaxBudget === undefined
  ) {
    return undefined;
  }
  return { roleId: agent.privateRoleId, maxBudget: agent.privateMaxBudget };
}

/**
 * Compact live Agent presence. Observations are not grants; the parent owns
 * transport and authorization. Local expiry drops stale live fields even when
 * refresh hangs. Each wait belongs to one live Session.
 */
export function AgentPresenceList({ agents, grants }: { agents: readonly AgentPresence[]; grants?: GrantAccess }) {
  const [selected, setSelected] = useState<string>();
  const [waitFilter, setWaitFilter] = useState<WaitFilter>('all');
  const visible = agents.filter((agent) => agent.agentId.trim() !== '');
  const presence = useLivePresence(visible);

  const rows = presence.map(({ agent, live }, index) => {
    const key =
      grants && agent.agentRevision > 0n && (!grants.memberIds || grants.memberIds.includes(agent.agentId))
        ? JSON.stringify([
            grants.tag,
            grants.projectId,
            grants.teamId,
            agent.agentId,
            agent.agentRevision.toString(),
            index,
            live.availability === 'offline',
          ])
        : undefined;
    return { agent, index, live, key, wait: humanWait(live.condition) };
  });
  const counts = { all: rows.length, input: 0, approval: 0 };
  for (const { wait } of rows) {
    if (wait) counts[wait]++;
  }
  const humanWaitTotal = counts.input + counts.approval;
  const activeFilter = counts[waitFilter] > 0 ? waitFilter : 'all';
  const shown = activeFilter === 'all' ? rows : rows.filter(({ wait }) => wait === activeFilter);
  const active = selected && shown.some(({ key }) => key === selected) ? selected : undefined;

  useEffect(() => {
    if (!active) setSelected(undefined);
  }, [active]);

  useEffect(() => {
    if (waitFilter !== activeFilter) setWaitFilter(activeFilter);
  }, [waitFilter, activeFilter]);

  if (!visible.length) return null;

  return (
    <div className="rounded-md border">
      {humanWaitTotal > 0 ? (
        <div className="border-border bg-muted/25 grid gap-2 border-b px-3 py-2">
          <div className="flex flex-wrap items-center gap-2">
            <MessageCircleQuestionIcon aria-hidden className="text-primary-ink size-3.5 shrink-0" />
            <h3 className="text-sm font-medium">Waiting for a person</h3>
            <Badge variant="secondary">{humanWaitTotal}</Badge>
            <span className="text-muted-foreground text-xs">
              Respond in the original Session. Delivery reviews are listed separately.
            </span>
          </div>
          <div role="group" aria-label="Filter human waits" className="flex flex-wrap gap-1.5">
            {(
              [
                { id: 'all', label: 'All Sessions', count: counts.all },
                { id: 'input', label: 'Waiting for input', count: counts.input },
                { id: 'approval', label: 'Waiting for approval', count: counts.approval },
              ] as const
            ).map((option) => {
              const pressed = activeFilter === option.id;
              const disabled = option.id !== 'all' && option.count === 0;
              return (
                <Button
                  key={option.id}
                  type="button"
                  size="sm"
                  variant={pressed ? 'default' : 'outline'}
                  aria-pressed={pressed}
                  disabled={disabled}
                  onClick={() => setWaitFilter(option.id)}
                >
                  {option.label}
                  <Badge variant={pressed ? 'outline' : 'secondary'}>{option.count}</Badge>
                </Button>
              );
            })}
          </div>
        </div>
      ) : null}
      <ul aria-label="Agent presence" aria-live="polite" className="divide-y">
        {shown.map(({ agent, index, live, key, wait }) => {
          const offline = live.availability === 'offline';
          const terms = advertisedTerms(agent, live);
          const inspectionOpen = !!key && key === active;
          const capacity = agent.historyCapacity;
          return (
            <li
              key={JSON.stringify([agent.agentId, agent.agentRevision.toString(), index])}
              className="flex flex-wrap items-center gap-2 px-3 py-2"
            >
              <span
                aria-hidden
                className={cn(
                  'size-1.5 shrink-0 rounded-full',
                  offline
                    ? 'bg-danger'
                    : wait
                      ? 'bg-warning'
                      : live.availability === 'ready'
                        ? 'bg-success'
                        : 'bg-muted-foreground',
                )}
              />
              <bdi className="font-mono text-sm wrap-anywhere whitespace-pre-wrap">{agent.agentId}</bdi>
              <span className="text-muted-foreground font-mono text-xs">Revision {agent.agentRevision.toString()}</span>
              <span className={cn('font-mono text-xs', offline ? 'text-danger-ink' : 'text-muted-foreground')}>
                {availabilityLabel[live.availability]}
              </span>
              {live.condition ? (
                <Badge variant={wait ? 'default' : 'secondary'}>{conditionLabel[live.condition]}</Badge>
              ) : null}
              {live.deliveryCapability ? <Badge variant="outline">{wakeLabel[live.deliveryCapability]}</Badge> : null}
              {terms ? (
                <>
                  <span
                    aria-label="Advertised role"
                    className="text-muted-foreground font-mono text-xs wrap-anywhere whitespace-pre-wrap"
                  >
                    Advertised role <bdi>{terms.roleId}</bdi>
                  </span>
                  <span
                    aria-label="Advertised maximum budget"
                    className="text-muted-foreground font-mono text-xs wrap-anywhere"
                  >
                    Max budget <bdi>{terms.maxBudget.toString()}</bdi>
                  </span>
                </>
              ) : null}
              {grants && key && (
                <Button
                  type="button"
                  className="ml-auto"
                  size="sm"
                  variant="outline"
                  aria-expanded={inspectionOpen}
                  onClick={() => setSelected(inspectionOpen ? undefined : key)}
                >
                  {inspectionOpen ? 'Hide grant' : 'Inspect grant'}
                </Button>
              )}
              {capacity === 'low' || capacity === 'exhausted' ? (
                <p
                  role="status"
                  aria-label={capacity === 'low' ? 'History capacity low' : 'History capacity exhausted'}
                  className={cn('w-full text-xs', capacity === 'exhausted' ? 'text-danger-ink' : 'text-warning-ink')}
                >
                  {capacity === 'low'
                    ? 'Peer history is almost full. Finish pending work and move to a fresh Session.'
                    : 'Peer history is full. New private assignments need a fresh Session.'}
                </p>
              ) : null}
              {grants && inspectionOpen && (
                <div className="w-full">
                  <AgentGrantInspection
                    key={key}
                    tag={grants.tag}
                    scope={{
                      projectId: grants.projectId,
                      teamId: grants.teamId,
                      agentId: agent.agentId,
                      agentRevision: agent.agentRevision,
                    }}
                    client={grants.client}
                    onUnauthenticated={grants.onUnauthenticated}
                  />
                </div>
              )}
            </li>
          );
        })}
      </ul>
    </div>
  );
}
