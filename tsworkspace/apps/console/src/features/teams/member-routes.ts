import type { HandoffEntry } from './activity-client';
import type { DirectRoutes } from './direct-routes-client';

export type MemberRoute = {
  agentId: string;
  permitted: boolean;
  incoming?: Observed;
  outgoing?: Observed;
};

type Observed = { count: number; latest: HandoffEntry };

function uniqueMembers(memberIds: readonly string[]): Set<string> {
  const members = new Set<string>();
  for (const id of memberIds) {
    if (id.trim().length > 0) members.add(id);
  }
  return members;
}

function pairPermitted(routes: DirectRoutes, members: ReadonlySet<string>, focus: string, other: string): boolean {
  if (routes.mode === 'mesh') return true;
  const supervisor = routes.supervisorAgentId;
  if (!supervisor || !members.has(supervisor)) return false;
  return focus === supervisor || other === supervisor;
}

function record(map: Map<string, Observed>, agentId: string, entry: HandoffEntry) {
  const current = map.get(agentId);
  if (!current) {
    map.set(agentId, { count: 1, latest: entry });
    return;
  }
  current.count += 1;
  // Keep the earlier page order when timestamps match.
  if (entry.timestampMs > current.latest.timestampMs) current.latest = entry;
}

function interactionMs(route: MemberRoute): bigint | undefined {
  const incoming = route.incoming?.latest.timestampMs;
  const outgoing = route.outgoing?.latest.timestampMs;
  if (incoming === undefined) return outgoing;
  if (outgoing === undefined) return incoming;
  return incoming >= outgoing ? incoming : outgoing;
}

/**
 * Signed routing and observed traffic for one current Team member.
 * Rows are every other unique nonblank roster member; policy marks permission,
 * and page handoffs fill counts even when the pair is blocked now.
 */
export function memberRoutes(
  routes: DirectRoutes,
  memberIds: readonly string[],
  entries: readonly HandoffEntry[],
  focus: string,
): MemberRoute[] {
  if (!focus.trim()) return [];
  const members = uniqueMembers(memberIds);
  if (!members.has(focus)) return [];

  const incoming = new Map<string, Observed>();
  const outgoing = new Map<string, Observed>();
  for (const entry of entries) {
    if (entry.senderAgentId === focus) {
      const other = entry.recipientAgentId;
      if (other !== focus && members.has(other)) record(outgoing, other, entry);
    } else if (entry.recipientAgentId === focus) {
      const other = entry.senderAgentId;
      if (other !== focus && members.has(other)) record(incoming, other, entry);
    }
  }

  const result: MemberRoute[] = [];
  for (const agentId of members) {
    if (agentId === focus) continue;
    const row: MemberRoute = {
      agentId,
      permitted: pairPermitted(routes, members, focus, agentId),
    };
    const from = incoming.get(agentId);
    const to = outgoing.get(agentId);
    if (from) row.incoming = from;
    if (to) row.outgoing = to;
    result.push(row);
  }

  result.sort((a, b) => {
    const aMs = interactionMs(a);
    const bMs = interactionMs(b);
    const aIdle = aMs === undefined;
    const bIdle = bMs === undefined;
    if (aIdle !== bIdle) return aIdle ? 1 : -1;
    if (aMs !== undefined && bMs !== undefined && aMs !== bMs) return aMs > bMs ? -1 : 1;
    return a.agentId < b.agentId ? -1 : a.agentId > b.agentId ? 1 : 0;
  });
  return result;
}
