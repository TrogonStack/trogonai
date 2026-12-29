import type { HandoffEntry } from './activity-client';

/** Hard cap on directed peer edges so the graph stays compact under dense activity. */
export const MAX_VISIBLE_MEMBER_FLOW_EDGES = 6;

export type Observed = {
  latest: HandoffEntry;
  count: number;
};

export type FlowEdge = Observed & { peerId: string };

type MemberFlow = {
  incoming: FlowEdge[];
  outgoing: FlowEdge[];
  hiddenIncoming: number;
  hiddenOutgoing: number;
};

function uniqueMembers(memberIds: readonly string[]): Set<string> {
  const members = new Set<string>();
  for (const id of memberIds) {
    if (id.trim().length > 0) members.add(id);
  }
  return members;
}

function record(map: Map<string, Observed>, peerId: string, entry: HandoffEntry) {
  const current = map.get(peerId);
  if (!current) {
    map.set(peerId, { count: 1, latest: entry });
    return;
  }
  current.count += 1;
  // Keep the earlier page order when timestamps match.
  if (entry.timestampMs > current.latest.timestampMs) current.latest = entry;
}

function bound(map: Map<string, Observed>): { edges: FlowEdge[]; hidden: number } {
  // Stable sort: equal timestamps keep first-seen (server) order.
  const ranked = [...map].sort(([, a], [, b]) => {
    if (a.latest.timestampMs === b.latest.timestampMs) return 0;
    return a.latest.timestampMs > b.latest.timestampMs ? -1 : 1;
  });
  const edges = ranked.slice(0, MAX_VISIBLE_MEMBER_FLOW_EDGES).map(([peerId, path]) => ({ peerId, ...path }));
  return { edges, hidden: ranked.length - edges.length };
}

export function observedPaths(entries: readonly HandoffEntry[], memberIds: readonly string[], focus: string) {
  const members = uniqueMembers(memberIds);
  const incoming = new Map<string, Observed>();
  const outgoing = new Map<string, Observed>();
  if (!members.has(focus)) return { members, incoming, outgoing };
  for (const entry of entries) {
    if (entry.senderAgentId === focus) {
      const other = entry.recipientAgentId;
      if (other !== focus && members.has(other)) record(outgoing, other, entry);
    } else if (entry.recipientAgentId === focus) {
      const other = entry.senderAgentId;
      if (other !== focus && members.has(other)) record(incoming, other, entry);
    }
  }

  return { members, incoming, outgoing };
}

export function memberFlow(entries: readonly HandoffEntry[], memberIds: readonly string[], focus: string): MemberFlow {
  const { incoming, outgoing } = observedPaths(entries, memberIds, focus);
  const from = bound(incoming);
  const to = bound(outgoing);
  return {
    incoming: from.edges,
    outgoing: to.edges,
    hiddenIncoming: from.hidden,
    hiddenOutgoing: to.hidden,
  };
}
