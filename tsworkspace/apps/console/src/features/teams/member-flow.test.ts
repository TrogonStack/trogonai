import { expect, it } from 'vitest';

import type { HandoffEntry } from './activity-client';
import { MAX_VISIBLE_MEMBER_FLOW_EDGES, memberFlow } from './member-flow';

function entry(overrides: Partial<HandoffEntry> = {}): HandoffEntry {
  return {
    handoffId: 'handoff-1',
    senderAgentId: 'agent:quinn',
    recipientAgentId: 'agent:remy',
    status: 'queued',
    replyTo: '',
    revision: 1n,
    timestampMs: 1_700_000_000_000n,
    ...overrides,
  };
}

it('drops absent members and self traffic before counting paths', () => {
  const members = ['agent:remy', 'agent:quinn'];
  const entries = [
    entry(),
    entry({ senderAgentId: 'agent:remy' }),
    entry({ senderAgentId: 'former' }),
    entry({ recipientAgentId: 'former' }),
  ];
  expect(memberFlow(entries, members, 'former').outgoing).toEqual([]);
  const paths = memberFlow(entries, members, 'agent:remy');
  expect(paths.incoming.map((edge) => edge.peerId)).toEqual(['agent:quinn']);
  expect(paths.outgoing).toEqual([]);
});

it('picks the latest timestamp and keeps server order on ties', () => {
  const members = ['agent:quinn', 'agent:remy'];
  const entries = [
    entry({ handoffId: 'older', timestampMs: 1n }),
    entry({ handoffId: 'first-tie', timestampMs: 2n }),
    entry({ handoffId: 'second-tie', timestampMs: 2n }),
  ];
  expect(memberFlow(entries, members, 'agent:remy').outgoing).toEqual([]);
  expect(memberFlow(entries, members, 'agent:remy').incoming).toEqual([
    {
      peerId: 'agent:quinn',
      count: 3,
      latest: expect.objectContaining({ handoffId: 'first-tie' }),
    },
  ]);
});

it('sorts by most recent timestamp and keeps server order on equal pair timestamps', () => {
  const flow = memberFlow(
    [
      entry({
        handoffId: 'sage-old',
        senderAgentId: 'agent:sage',
        recipientAgentId: 'agent:quinn',
        timestampMs: 10n,
      }),
      entry({
        handoffId: 'remy-new',
        senderAgentId: 'agent:remy',
        recipientAgentId: 'agent:quinn',
        timestampMs: 30n,
      }),
      entry({
        handoffId: 'ada-mid',
        senderAgentId: 'agent:ada',
        recipientAgentId: 'agent:quinn',
        timestampMs: 20n,
      }),
      entry({
        handoffId: 'zoe-same',
        senderAgentId: 'agent:zoe',
        recipientAgentId: 'agent:quinn',
        timestampMs: 30n,
      }),
    ],
    ['agent:quinn', 'agent:ada', 'agent:remy', 'agent:sage', 'agent:zoe'],
    'agent:quinn',
  );

  expect(flow.incoming.map((edge) => edge.peerId)).toEqual(['agent:remy', 'agent:zoe', 'agent:ada', 'agent:sage']);
  expect(flow.outgoing).toEqual([]);
});

it('caps each direction at six peers and reports hidden pair counts', () => {
  const members = Array.from({ length: MAX_VISIBLE_MEMBER_FLOW_EDGES + 3 }, (_, index) => `agent:p${index}`);
  members.unshift('agent:hub');
  const entries = members.slice(1).flatMap((peerId, index) => [
    entry({
      handoffId: `in-${index}`,
      senderAgentId: peerId,
      recipientAgentId: 'agent:hub',
      timestampMs: BigInt(100 - index),
    }),
    entry({
      handoffId: `out-${index}`,
      senderAgentId: 'agent:hub',
      recipientAgentId: peerId,
      timestampMs: BigInt(1000 - index),
    }),
  ]);

  const flow = memberFlow(entries, members, 'agent:hub');
  expect(flow.incoming).toHaveLength(MAX_VISIBLE_MEMBER_FLOW_EDGES);
  expect(flow.outgoing).toHaveLength(MAX_VISIBLE_MEMBER_FLOW_EDGES);
  expect(flow.hiddenIncoming).toBe(3);
  expect(flow.hiddenOutgoing).toBe(3);
  expect(flow.incoming.map((edge) => edge.peerId)).toEqual(members.slice(1, 1 + MAX_VISIBLE_MEMBER_FLOW_EDGES));
  expect(flow.outgoing.map((edge) => edge.peerId)).toEqual(members.slice(1, 1 + MAX_VISIBLE_MEMBER_FLOW_EDGES));
  expect(flow.incoming[0]?.latest.handoffId).toBe('in-0');
  expect(flow.outgoing[0]?.latest.handoffId).toBe('out-0');
});
