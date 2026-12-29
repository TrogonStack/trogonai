import type { HandoffEntry } from './activity-client';

export function inverseAgents(a: HandoffEntry, b: HandoffEntry) {
  return a.senderAgentId === b.recipientAgentId && a.recipientAgentId === b.senderAgentId;
}

const pendingStatuses = new Set([
  'accepted',
  'queued',
  'paused',
  'awaiting_review',
  'prepared',
  'turn_reserved',
  'turn_retry_ready',
  'turn_retry_approved',
  'turns_exhausted',
]);

/** Only show a unique reverse reply to an original on this authorized page. */
export function pendingReplies(entries: readonly HandoffEntry[]): HandoffEntry[] {
  const byId = new Map<string, HandoffEntry | undefined>();
  for (const entry of entries) {
    if (entry.handoffId) byId.set(entry.handoffId, byId.has(entry.handoffId) ? undefined : entry);
  }

  // Check ambiguity before filtering statuses. Even an acknowledged sibling
  // means this page cannot identify a single reply to the request.
  const replies = new Map<string, HandoffEntry | undefined>();
  for (const reply of entries) {
    const original = byId.get(reply.replyTo);
    if (!original || original.replyTo || !inverseAgents(original, reply)) continue;
    if (reply.senderAgentId === reply.recipientAgentId) continue;
    replies.set(reply.replyTo, replies.has(reply.replyTo) ? undefined : byId.get(reply.handoffId));
  }
  return Array.from(replies.values())
    .filter((reply): reply is HandoffEntry => !!reply && pendingStatuses.has(reply.status))
    .sort((a, b) => (a.timestampMs === b.timestampMs ? 0 : a.timestampMs > b.timestampMs ? -1 : 1));
}
