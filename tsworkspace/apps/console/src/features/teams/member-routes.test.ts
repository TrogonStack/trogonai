import { expect, it } from 'vitest';

import type { HandoffEntry } from './activity-client';
import type { DirectRoutes } from './direct-routes-client';
import { memberRoutes } from './member-routes';

function routes(overrides: Partial<DirectRoutes> = {}): DirectRoutes {
  return { revision: 1n, mode: 'mesh', supervisorAgentId: '', ...overrides };
}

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

it('lists every other unique current member for mesh focus, never self', () => {
  expect(
    memberRoutes(routes(), ['agent:quinn', 'agent:remy', '', '  ', 'agent:sage', 'agent:remy'], [], 'agent:quinn').map(
      (row) => row.agentId,
    ),
  ).toEqual(['agent:remy', 'agent:sage']);
  expect(memberRoutes(routes(), ['agent:solo'], [], 'agent:solo')).toEqual([]);
  expect(memberRoutes(routes(), ['agent:quinn', 'agent:remy'], [], '')).toEqual([]);
  expect(memberRoutes(routes(), ['agent:quinn', 'agent:remy'], [], 'agent:missing')).toEqual([]);
});

it('marks supervisor spokes only and blocks every pair when the lead is missing', () => {
  const members = ['agent:quinn', 'agent:remy', 'agent:sage'];
  expect(
    memberRoutes(routes({ mode: 'supervisor', supervisorAgentId: 'agent:quinn' }), members, [], 'agent:quinn').map(
      (row) => [row.agentId, row.permitted],
    ),
  ).toEqual([
    ['agent:remy', true],
    ['agent:sage', true],
  ]);
  expect(
    memberRoutes(routes({ mode: 'supervisor', supervisorAgentId: 'agent:quinn' }), members, [], 'agent:remy').map(
      (row) => [row.agentId, row.permitted],
    ),
  ).toEqual([
    ['agent:quinn', true],
    ['agent:sage', false],
  ]);
  expect(
    memberRoutes(
      routes({ mode: 'supervisor', supervisorAgentId: 'agent:quinn' }),
      ['agent:remy', 'agent:sage'],
      [],
      'agent:remy',
    ).map((row) => [row.agentId, row.permitted]),
  ).toEqual([['agent:sage', false]]);
  expect(
    memberRoutes(routes({ mode: 'supervisor', supervisorAgentId: '' }), members, [], 'agent:remy').every(
      (row) => !row.permitted,
    ),
  ).toBe(true);
});

it('keeps both directions, every status, and page-scoped blocked traffic', () => {
  const members = ['agent:quinn', 'agent:remy', 'agent:sage'];
  const rows = memberRoutes(
    routes({ mode: 'supervisor', supervisorAgentId: 'agent:quinn' }),
    members,
    [
      entry({
        handoffId: 'in-1',
        senderAgentId: 'agent:sage',
        recipientAgentId: 'agent:remy',
        status: 'retired',
        timestampMs: 1_700_000_000_050n,
      }),
      entry({
        handoffId: 'out-1',
        senderAgentId: 'agent:remy',
        recipientAgentId: 'agent:sage',
        status: 'cancelled',
        revision: 2n,
        timestampMs: 1_700_000_000_100n,
      }),
      entry({
        handoffId: 'spoke',
        senderAgentId: 'agent:quinn',
        recipientAgentId: 'agent:remy',
        status: 'paused',
        revision: 3n,
        timestampMs: 1_700_000_000_010n,
      }),
    ],
    'agent:remy',
  );

  expect(rows.map((row) => row.agentId)).toEqual(['agent:sage', 'agent:quinn']);
  expect(rows[0]).toMatchObject({
    agentId: 'agent:sage',
    permitted: false,
    incoming: { count: 1, latest: { handoffId: 'in-1', status: 'retired' } },
    outgoing: { count: 1, latest: { handoffId: 'out-1', status: 'cancelled' } },
  });
  expect(rows[1]).toMatchObject({
    agentId: 'agent:quinn',
    permitted: true,
    incoming: { count: 1, latest: { handoffId: 'spoke' } },
  });
  expect(rows[1]?.outgoing).toBeUndefined();
});

it('ignores stale leavers, unrelated pairs, and self traffic', () => {
  const rows = memberRoutes(
    routes(),
    ['agent:quinn', 'agent:remy'],
    [
      entry({
        handoffId: 'stale-out',
        senderAgentId: 'agent:quinn',
        recipientAgentId: 'agent:gone',
        timestampMs: 9n,
      }),
      entry({
        handoffId: 'stale-in',
        senderAgentId: 'agent:gone',
        recipientAgentId: 'agent:quinn',
        timestampMs: 8n,
      }),
      entry({
        handoffId: 'unrelated',
        senderAgentId: 'agent:remy',
        recipientAgentId: 'agent:sage',
        timestampMs: 7n,
      }),
      entry({
        handoffId: 'self',
        senderAgentId: 'agent:quinn',
        recipientAgentId: 'agent:quinn',
        timestampMs: 6n,
      }),
      entry({
        handoffId: 'live',
        senderAgentId: 'agent:remy',
        recipientAgentId: 'agent:quinn',
        timestampMs: 5n,
      }),
    ],
    'agent:quinn',
  );

  expect(rows).toHaveLength(1);
  expect(rows[0]).toEqual({
    agentId: 'agent:remy',
    permitted: true,
    incoming: {
      count: 1,
      latest: expect.objectContaining({ handoffId: 'live' }),
    },
  });
});

it('picks the latest timestamp and keeps server order on ties', () => {
  const members = ['agent:quinn', 'agent:remy'];
  const entries = [
    entry({ handoffId: 'older', timestampMs: 1n }),
    entry({ handoffId: 'first-tie', timestampMs: 2n }),
    entry({ handoffId: 'second-tie', timestampMs: 2n }),
  ];
  expect(memberRoutes(routes(), members, entries, 'agent:remy')[0]?.outgoing).toBeUndefined();
  expect(memberRoutes(routes(), members, entries, 'agent:remy')[0]?.incoming).toMatchObject({
    count: 3,
    latest: { handoffId: 'first-tie' },
  });
});

it('sorts by most recent interaction, then agent ID, with idle rows last', () => {
  const rows = memberRoutes(
    routes(),
    ['agent:quinn', 'agent:ada', 'agent:remy', 'agent:sage', 'agent:zoe', 'agent:idle'],
    [
      entry({
        handoffId: 'sage-old',
        senderAgentId: 'agent:sage',
        recipientAgentId: 'agent:quinn',
        timestampMs: 10n,
      }),
      entry({
        handoffId: 'remy-new',
        senderAgentId: 'agent:quinn',
        recipientAgentId: 'agent:remy',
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
    'agent:quinn',
  );

  expect(rows.map((row) => row.agentId)).toEqual(['agent:remy', 'agent:zoe', 'agent:ada', 'agent:sage', 'agent:idle']);
});

it('preserves hostile agent IDs as opaque roster keys', () => {
  const hostile = 'agent:<img src=x onerror=alert(1)>"\'';
  const rows = memberRoutes(
    routes(),
    ['agent:quinn', hostile],
    [
      entry({
        handoffId: 'hostile',
        senderAgentId: hostile,
        recipientAgentId: 'agent:quinn',
        status: 'accepted',
        timestampMs: 1n,
      }),
    ],
    'agent:quinn',
  );
  expect(rows).toEqual([
    {
      agentId: hostile,
      permitted: true,
      incoming: {
        count: 1,
        latest: expect.objectContaining({ handoffId: 'hostile', senderAgentId: hostile }),
      },
    },
  ]);
});

it('projects only the selected member in a dense roster', () => {
  const members = Array.from({ length: 4096 }, (_, index) => `agent:m${String(index).padStart(4, '0')}`);
  const focus = members[0]!;
  const rows = memberRoutes(routes(), members, [], focus);
  expect(rows).toHaveLength(4095);
  expect(rows.every((row) => row.permitted && row.agentId !== focus && !row.incoming && !row.outgoing)).toBe(true);
  expect(rows[0]?.agentId).toBe('agent:m0001');
  expect(rows[rows.length - 1]?.agentId).toBe('agent:m4095');
  expect(JSON.stringify(rows[0])).not.toMatch(/sample|example/i);
});
