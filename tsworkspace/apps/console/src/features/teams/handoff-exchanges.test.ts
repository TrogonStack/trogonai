import { expect, it } from 'vitest';

import type { HandoffEntry } from './activity-client';
import { pendingReplies } from './handoff-exchanges';

function entry(overrides: Partial<HandoffEntry> = {}): HandoffEntry {
  return {
    handoffId: 'msg-private-9',
    senderAgentId: 'agent:quinn',
    recipientAgentId: 'agent:remy',
    status: 'accepted',
    replyTo: '',
    revision: 1n,
    timestampMs: 1_700_000_000_000n,
    ...overrides,
  };
}

const original = entry();
const reply = entry({
  handoffId: 'msg-reply-9',
  senderAgentId: 'agent:remy',
  recipientAgentId: 'agent:quinn',
  status: 'queued',
  replyTo: 'msg-private-9',
  revision: 2n,
  timestampMs: 1_700_000_000_050n,
});

it('matches by exact reverse identities and request ID, regardless of page order', () => {
  expect(pendingReplies([reply, original])).toEqual([reply]);
  expect(pendingReplies([original])).toEqual([]);
  expect(pendingReplies([reply])).toEqual([]);
  expect(pendingReplies([original, { ...reply, replyTo: 'other' }])).toEqual([]);
  expect(pendingReplies([original, { ...reply, recipientAgentId: 'agent:other' }])).toEqual([]);
  expect(pendingReplies([original, { ...reply, senderAgentId: 'agent:quinn' }])).toEqual([]);
  expect(pendingReplies([{ ...original, replyTo: 'prior' }, reply])).toEqual([]);
});

it('omits ambiguous, duplicate and self-referential entries', () => {
  const sibling = { ...reply, handoffId: 'second', status: 'acknowledged' };
  expect(pendingReplies([original, reply, sibling])).toEqual([]);
  expect(pendingReplies([original, original, reply])).toEqual([]);
  expect(pendingReplies([original, reply, reply])).toEqual([]);
  expect(pendingReplies([original, reply, { ...sibling, handoffId: reply.handoffId, replyTo: 'other' }])).toEqual([]);
  expect(pendingReplies([{ ...reply, replyTo: reply.handoffId }])).toEqual([]);
  expect(
    pendingReplies([
      { ...original, recipientAgentId: original.senderAgentId },
      { ...reply, senderAgentId: original.senderAgentId },
    ]),
  ).toEqual([]);
});

it.each(['acknowledged', 'expired', 'retired', 'cancelled', 'unavailable', 'unknown'])('omits %s replies', (status) =>
  expect(pendingReplies([original, { ...reply, status }])).toEqual([]),
);

it.each([
  'accepted',
  'queued',
  'prepared',
  'paused',
  'awaiting_review',
  'turn_reserved',
  'turn_retry_ready',
  'turn_retry_approved',
  'turns_exhausted',
])('retains an unresolved %s reply without inferring completion', (status) => {
  const pending = { ...reply, status };
  expect(pendingReplies([original, pending])).toEqual([pending]);
});

it('orders by reply time with stable ties even when requests arrived in a different order', () => {
  const later = { ...original, handoffId: 'later', timestampMs: original.timestampMs + 1n };
  const earlierReply = {
    ...reply,
    handoffId: 'earlier',
    replyTo: later.handoffId,
    timestampMs: reply.timestampMs - 1n,
  };
  expect(pendingReplies([later, original, earlierReply, reply])).toEqual([reply, earlierReply]);
  const tied = { ...earlierReply, timestampMs: reply.timestampMs };
  expect(pendingReplies([later, original, tied, reply])).toEqual([tied, reply]);
});
