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
function stale(expiresAtMs: bigint, nowMs: number): boolean {
  return expiresAtMs > 0n && BigInt(nowMs) >= expiresAtMs;
}

export function liveFields(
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

export function usePresenceClock(agents: readonly AgentPresence[]) {
  const [nowMs, setNowMs] = useState(() => Date.now());
  const deadline = nextDeadlineMs(agents, nowMs);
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

  return nowMs;
}
