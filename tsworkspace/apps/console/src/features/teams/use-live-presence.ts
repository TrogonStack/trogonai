import { useEffect, useState } from 'react';

import type { AgentPresence } from './activity-client';

const maxTimer = 2_147_483_647;

export const availabilityLabel = {
  offline: 'Offline',
  unknown: 'Unknown',
  ready: 'Ready',
  busy: 'Busy',
  blocked: 'Blocked',
  draining: 'Draining',
};

export const conditionLabel = {
  rate_limit: 'Rate limit',
  authentication: 'Authentication',
  budget: 'Budget',
  approval: 'Waiting for approval',
  input: 'Waiting for input',
  failed: 'Failed',
};

export type LivePresence = Pick<AgentPresence, 'availability' | 'condition' | 'deliveryCapability'>;

function stale(expiresAtMs: bigint, nowMs: number): boolean {
  return expiresAtMs > 0n && BigInt(nowMs) >= expiresAtMs;
}

function liveFields(agent: AgentPresence, nowMs: number): LivePresence {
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

/**
 * Live Agent presence fields with a local expiry clock. Observations are not
 * grants; the parent owns transport. Local expiry drops stale live fields even
 * when refresh hangs. The returned rows keep the supplied order.
 */
export function useLivePresence(
  agents: readonly AgentPresence[],
): ReadonlyArray<{ agent: AgentPresence; live: LivePresence }> {
  const [nowMs, setNowMs] = useState(() => Date.now());
  // Wall clock can move between renders; never let it move backwards past a
  // stored reading, so an expired observation stays offline after a clock jump.
  const now = Math.max(nowMs, Date.now());
  const deadline = nextDeadlineMs(agents, now);

  useEffect(() => {
    if (deadline === undefined) return;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const arm = () => {
      const remaining = deadline - Date.now();
      if (remaining <= 0) {
        setNowMs((prev) => Math.max(prev, Date.now()));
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

  return agents.map((agent) => ({ agent, live: liveFields(agent, now) }));
}
