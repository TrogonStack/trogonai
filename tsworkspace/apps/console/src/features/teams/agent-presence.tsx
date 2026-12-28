import { useEffect, useState } from 'react';

import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { cn } from '@/lib/utils';

import type { AgentPresence } from './activity-client';
import { AgentGrantInspection } from './agent-grant-inspection';
import type { RoleGrantClient } from './role-grant-client';

type GrantAccess = {
  tag: string;
  projectId: string;
  teamId: string;
  client: RoleGrantClient;
  memberIds?: readonly string[];
  onUnauthenticated: () => void;
};

const maxTimer = 2_147_483_647;

const availabilityLabel = {
  offline: 'Offline',
  unknown: 'Unknown',
  ready: 'Ready',
  busy: 'Busy',
  blocked: 'Blocked',
  draining: 'Draining',
};
const conditionLabel = {
  rate_limit: 'Rate limit',
  authentication: 'Authentication',
  budget: 'Budget',
  approval: 'Approval',
  input: 'Input',
  failed: 'Failed',
};
const wakeLabel = {
  on_user_prompt: 'On user prompt',
  autonomous_idle_wake: 'Autonomous idle wake',
  private_role_worker: 'Private role worker',
};

function stale(expiresAtMs: bigint, nowMs: number): boolean {
  return expiresAtMs > 0n && BigInt(nowMs) >= expiresAtMs;
}

function liveFields(
  agent: AgentPresence,
  nowMs: number,
): Pick<AgentPresence, 'availability' | 'condition' | 'deliveryCapability'> {
  if (agent.availability === 'offline' || stale(agent.expiresAtMs, nowMs)) {
    return { availability: 'offline', condition: '', deliveryCapability: '' };
  }
  return {
    availability: agent.availability,
    condition: agent.condition,
    deliveryCapability: agent.deliveryCapability,
  };
}

function nextDeadlineMs(agents: readonly AgentPresence[], nowMs: number): number | undefined {
  let next: number | undefined;
  for (const agent of agents) {
    if (agent.availability === 'offline' || agent.expiresAtMs <= 0n) continue;
    if (stale(agent.expiresAtMs, nowMs)) continue;
    const at = Number(agent.expiresAtMs);
    if (!Number.isFinite(at)) continue;
    if (next === undefined || at < next) next = at;
  }
  return next;
}

function advertisedTerms(
  agent: AgentPresence,
  live: ReturnType<typeof liveFields>,
): { roleId: string; maxBudget: bigint } | undefined {
  if (
    live.deliveryCapability !== 'private_role_worker' ||
    live.availability !== 'ready' ||
    live.condition ||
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
 * refresh hangs.
 */
export function AgentPresenceList({ agents, grants }: { agents: readonly AgentPresence[]; grants?: GrantAccess }) {
  const [selected, setSelected] = useState<string>();

  const [nowMs, setNowMs] = useState(() => Date.now());
  const visible = agents.filter((agent) => agent.agentId.trim() !== '');
  const deadline = nextDeadlineMs(visible, nowMs);
  const keys = visible.map((agent, index) =>
    grants && agent.agentRevision > 0n && (!grants.memberIds || grants.memberIds.includes(agent.agentId))
      ? JSON.stringify([
          grants.tag,
          grants.projectId,
          grants.teamId,
          agent.agentId,
          agent.agentRevision.toString(),
          index,
        ])
      : undefined,
  );
  const active = selected && keys.includes(selected) ? selected : undefined;
  useEffect(() => {
    if (!active) setSelected(undefined);
  }, [active]);

  useEffect(() => {
    if (deadline === undefined) return;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const arm = () => {
      const remaining = deadline - Date.now();
      if (remaining <= 0) {
        setNowMs(Date.now());
        return;
      }
      if (remaining > maxTimer) {
        timer = setTimeout(arm, maxTimer);
        return;
      }
      timer = setTimeout(arm, remaining);
    };
    arm();
    return () => {
      if (timer !== undefined) clearTimeout(timer);
    };
  }, [deadline]);

  if (!visible.length) return null;

  return (
    <ul aria-label="Agent presence" aria-live="polite" className="divide-y rounded-md border">
      {visible.map((agent, index) => {
        const live = liveFields(agent, nowMs);
        const offline = live.availability === 'offline';
        const terms = advertisedTerms(agent, live);
        const key = keys[index];
        const inspectionOpen = !!key && key === active;
        return (
          <li
            key={JSON.stringify([agent.agentId, agent.agentRevision.toString(), index])}
            className="flex flex-wrap items-center gap-2 px-3 py-2"
          >
            <span
              aria-hidden
              className={cn(
                'size-1.5 shrink-0 rounded-full',
                offline ? 'bg-danger' : live.availability === 'ready' ? 'bg-success' : 'bg-muted-foreground',
              )}
            />
            <bdi className="font-mono text-sm wrap-anywhere whitespace-pre-wrap">{agent.agentId}</bdi>
            <span className="text-muted-foreground font-mono text-xs">Revision {agent.agentRevision.toString()}</span>
            <span className={cn('font-mono text-xs', offline ? 'text-danger-ink' : 'text-muted-foreground')}>
              {availabilityLabel[live.availability]}
            </span>
            {live.condition ? <Badge variant="secondary">{conditionLabel[live.condition]}</Badge> : null}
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
  );
}
