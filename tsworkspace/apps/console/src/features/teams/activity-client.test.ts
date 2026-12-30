import { create, fromBinary, isFieldSet, toBinary } from '@bufbuild/protobuf';
import { Code } from '@connectrpc/connect';
import { teamCollaboration } from '@trogonai/proto';
import { afterEach, expect, it, vi } from 'vitest';

import {
  activityClient,
  canRetireHandoff,
  eligiblePendingPrivateRequests,
  handoffStatusLabel,
  opaqueId,
  turnRetryAction,
  type AutomaticWorkStatus,
  type HandoffEntry,
  type HandoffRequestedWork,
} from './activity-client';

function privateRequest(overrides: Partial<HandoffEntry> = {}): HandoffEntry {
  return {
    handoffId: 'msg-private-1',
    senderAgentId: 'agent:quinn',
    recipientAgentId: 'agent:remy',
    status: 'accepted',
    replyTo: '',
    revision: 1n,
    timestampMs: 1_700_000_000_000n,
    ...overrides,
  };
}

const automaticTaskId = 'a'.repeat(32);

it('keeps only opaque pending private requests that are not replies, terminal, or host-issued', () => {
  expect(opaqueId('msg-1')).toBe(true);
  expect(opaqueId('')).toBe(false);
  expect(opaqueId(' spaced')).toBe(false);
  expect(opaqueId('a'.repeat(129))).toBe(false);
  expect(opaqueId('bad\nid')).toBe(false);
  expect(opaqueId('é'.repeat(65))).toBe(false);
  expect(opaqueId('bad\u007fid')).toBe(false);
  const eligible = eligiblePendingPrivateRequests([
    privateRequest({ handoffId: 'invalid token' }),
    privateRequest({ status: 'revoked' }),
    privateRequest(),
    privateRequest({ handoffId: 'reply-1', replyTo: 'msg-private-1', status: 'queued' }),
    privateRequest({ handoffId: 'cancelled-1', status: 'cancelled' }),
    privateRequest({ handoffId: 'acked-1', status: 'acknowledged' }),
    privateRequest({ handoffId: 'expired-1', status: 'expired' }),
    privateRequest({ handoffId: 'queued-1', status: 'queued' }),
    privateRequest({ handoffId: 'paused-1', status: 'paused' }),
    privateRequest({ handoffId: 'prepared-1', status: 'prepared' }),
    privateRequest({ handoffId: 'review-1', status: 'awaiting_review' }),
    privateRequest({ handoffId: ' invalid', status: 'accepted' }),
    privateRequest({ handoffId: 'auto-1', automaticTaskId }),
  ]);
  expect(eligible.map((entry) => entry.handoffId)).toEqual(['msg-private-1', 'queued-1', 'paused-1', 'prepared-1']);
});

afterEach(() => {
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

it('rejects history requests without a handoff id or with a non-positive cursor before calling the host', async () => {
  const request = vi.fn<typeof fetch>();
  vi.stubGlobal('fetch', request);
  const client = activityClient('current');
  await expect(
    client.getHandoffHistory({ project: 'shop.eu', teamId: 'checkout.*', handoffId: '' }),
  ).rejects.toMatchObject({ code: Code.InvalidArgument });
  await expect(
    client.getHandoffHistory({
      project: 'shop.eu',
      teamId: 'checkout.*',
      handoffId: 'handoff-1',
      beforeRevision: 0n,
    }),
  ).rejects.toMatchObject({ code: Code.InvalidArgument });
  expect(request).not.toHaveBeenCalled();
});

const handoff = { project: 'shop.eu', teamId: 'checkout.*', handoffId: 'handoff-1' };
function response(revisions: bigint[], nextBeforeRevision = 0n) {
  const schema = teamCollaboration.GetHandoffHistoryResponseSchema;
  const message = create(schema, {
    decisions: revisions.map((revision) => ({
      revision,
      action: 'pause',
      actorId: 'admin',
      reason: 'Review changes',
      timestampMs: 1700000000000n,
    })),
    nextBeforeRevision,
  });
  return new Response(Uint8Array.from(toBinary(schema, message)), { headers: { 'content-type': 'application/proto' } });
}

it('reads signed history using the selected session and preserves the exclusive 64-bit cursor', async () => {
  const beforeRevision = 9007199254740995n;
  const request = vi.fn<typeof fetch>().mockResolvedValueOnce(response([beforeRevision - 1n], beforeRevision - 1n));
  vi.stubGlobal('fetch', request);
  const page = await activityClient('current').getHandoffHistory({ ...handoff, beforeRevision });
  expect(page.nextBeforeRevision).toBe(beforeRevision - 1n);
  const [url, init] = request.mock.calls[0]!;
  expect(url).toBe(window.location.origin + '/trogonai.teams.v1alpha1.TeamCollaborationService/GetHandoffHistory');
  expect(init?.cache).toBe('no-store');
  const headers = new Headers(init?.headers);
  expect(headers.get('trogonai-session')).toBe('current');
  expect(headers.has('authorization')).toBe(false);
  const wire = fromBinary(teamCollaboration.GetHandoffHistoryRequestSchema, init?.body as Uint8Array);
  expect(wire).toMatchObject({
    projectId: { value: handoff.project },
    teamId: { value: handoff.teamId },
    handoffId: handoff.handoffId,
    beforeRevision,
  });
});

it('discards duplicate, overlapping, oversized and misordered pages and invalid continuation cursors', async () => {
  const request = vi.fn<typeof fetch>();
  vi.stubGlobal('fetch', request);
  const client = activityClient('current');
  for (const reply of [
    response([4n, 4n]),
    response([3n, 4n]),
    response([42n]),
    response([4n, 3n], 4n),
    response([], 2n),
    response(Array.from({ length: 21 }, (_, i) => BigInt(40 - i))),
  ]) {
    request.mockResolvedValueOnce(reply);
    await expect(client.getHandoffHistory({ ...handoff, beforeRevision: 42n })).rejects.toMatchObject({
      code: Code.DataLoss,
    });
  }
});

it.each(['request_review', 'approve_delivery', 'retire', 'approve_turn_2', 'approve_turn_3'] as const)(
  'preserves verified %s decisions in handoff history',
  async (action) => {
    const schema = teamCollaboration.GetHandoffHistoryResponseSchema;
    const message = create(schema, {
      decisions: [
        {
          revision: 3n,
          action,
          actorId: 'person:kit',
          reason: 'Second administrator delivery review',
          timestampMs: 1_700_000_000_000n,
        },
      ],
      nextBeforeRevision: 0n,
    });
    vi.stubGlobal(
      'fetch',
      vi.fn<typeof fetch>().mockResolvedValueOnce(
        new Response(Uint8Array.from(toBinary(schema, message)), {
          headers: { 'content-type': 'application/proto' },
        }),
      ),
    );
    const page = await activityClient('current').getHandoffHistory(handoff);
    expect(page.decisions).toEqual([
      {
        revision: 3n,
        action,
        actorId: 'person:kit',
        reason: 'Second administrator delivery review',
        timestampMs: 1_700_000_000_000n,
      },
    ]);
  },
);

it('rejects unrecognized handoff decision actions', async () => {
  const schema = teamCollaboration.GetHandoffHistoryResponseSchema;
  const message = create(schema, {
    decisions: [
      {
        revision: 3n,
        action: 'tool_approve',
        actorId: 'person:kit',
        reason: 'Not a delivery review',
        timestampMs: 1_700_000_000_000n,
      },
    ],
    nextBeforeRevision: 0n,
  });
  vi.stubGlobal(
    'fetch',
    vi.fn<typeof fetch>().mockResolvedValueOnce(
      new Response(Uint8Array.from(toBinary(schema, message)), {
        headers: { 'content-type': 'application/proto' },
      }),
    ),
  );
  await expect(activityClient('current').getHandoffHistory(handoff)).rejects.toMatchObject({
    code: Code.DataLoss,
  });
});

it('rejects unpinned, unrecognized and contradictory Agent observations', async () => {
  const request = vi.fn<typeof fetch>();
  vi.stubGlobal('fetch', request);
  const schema = teamCollaboration.GetActivityResponseSchema;
  const base = {
    agentId: 'remy',
    agentRevision: 1n,
    availability: 'ready',
    expiresAtMs: 42n,
    deliveryCapability: 'on_user_prompt',
  };
  for (const invalid of [
    { agentRevision: 0n },
    { agentId: ' ' },
    { availability: 'active' },
    { condition: 'unexpected' },
    { deliveryCapability: 'unverified' },
    { historyCapacity: '' },
    { historyCapacity: 'unknown' },
    { historyCapacity: ' low' },
    { deliveryCapability: 'private_role_worker', privateRoleId: 'reviewer' },
    { deliveryCapability: 'private_role_worker', privateMaxBudget: 3n },
    { deliveryCapability: 'private_role_worker', privateRoleId: 'reviewer', privateMaxBudget: 0n },
    { deliveryCapability: 'private_role_worker', privateRoleId: '', privateMaxBudget: 0n },
    { deliveryCapability: 'private_role_worker', privateRoleId: ' reviewer', privateMaxBudget: 3n },
    { deliveryCapability: 'private_role_worker', privateRoleId: 'é'.repeat(65), privateMaxBudget: 3n },
    { privateRoleId: 'reviewer', privateMaxBudget: 3n },
    {
      deliveryCapability: 'private_role_worker',
      privateRoleId: 'reviewer',
      privateMaxBudget: 3n,
      availability: 'busy',
    },
    {
      deliveryCapability: 'private_role_worker',
      privateRoleId: 'reviewer',
      privateMaxBudget: 3n,
      condition: 'approval',
    },
    { availability: 'offline' },
    { expiresAtMs: 0n },
    { availability: 'offline', deliveryCapability: '', expiresAtMs: 0n, condition: 'approval' },
  ]) {
    const bytes = toBinary(schema, create(schema, { agents: [{ ...base, ...invalid }] }));
    request.mockResolvedValueOnce(
      new Response(Uint8Array.from(bytes), { headers: { 'content-type': 'application/proto' } }),
    );
    await expect(
      activityClient('current').getActivity('shop', 'checkout', new AbortController().signal),
    ).rejects.toMatchObject({ code: Code.DataLoss });
  }
});

it.each([
  { availability: 'ready', deliveryCapability: 'private_role_worker', expiresAtMs: 1_700_000_000_042n },
  {
    availability: 'ready',
    deliveryCapability: 'private_role_worker',
    expiresAtMs: 1_700_000_000_042n,
    privateRoleId: 'reviewer',
    privateMaxBudget: 9_007_199_254_740_995n,
  },
  { availability: 'ready', deliveryCapability: 'on_user_prompt', expiresAtMs: 42n, historyCapacity: 'available' },
  { availability: 'ready', deliveryCapability: 'on_user_prompt', expiresAtMs: 42n, historyCapacity: 'low' },
  { availability: 'offline', deliveryCapability: '', expiresAtMs: 0n, historyCapacity: 'exhausted' },
  { availability: 'offline', deliveryCapability: '', expiresAtMs: 0n },
])('decodes $availability Agent presence without granting permissions', async (observation) => {
  const schema = teamCollaboration.GetActivityResponseSchema;
  const agent = { agentId: 'agent:remy', agentRevision: 3n, condition: '', ...observation };
  const bytes = toBinary(schema, create(schema, { agents: [agent] }));
  const request = vi
    .fn<typeof fetch>()
    .mockResolvedValueOnce(new Response(Uint8Array.from(bytes), { headers: { 'content-type': 'application/proto' } }));
  vi.stubGlobal('fetch', request);

  const activity = await activityClient('current').getActivity('shop', 'checkout', new AbortController().signal);
  expect(activity.agents).toEqual([agent]);
  expect(activity.canControl).toBe(false);
  expect(activity.canManageWork).toBe(false);
  expect(activity.canManageRoles).toBeUndefined();
  expect(activity.canManageDelegations).toBeUndefined();
  expect(activity.sessionInputEnabled).toBeUndefined();
});

it.each([
  { sessionInputEnabled: true, expected: true },
  { sessionInputEnabled: false, expected: undefined },
  { sessionInputEnabled: undefined, expected: undefined },
])(
  'propagates sessionInputEnabled only as an optional true flag ($sessionInputEnabled)',
  async ({ sessionInputEnabled, expected }) => {
    const schema = teamCollaboration.GetActivityResponseSchema;
    const bytes = toBinary(schema, create(schema, sessionInputEnabled === undefined ? {} : { sessionInputEnabled }));
    vi.stubGlobal(
      'fetch',
      vi
        .fn<typeof fetch>()
        .mockResolvedValueOnce(
          new Response(Uint8Array.from(bytes), { headers: { 'content-type': 'application/proto' } }),
        ),
    );

    const activity = await activityClient('current').getActivity('shop', 'checkout', new AbortController().signal);
    expect(activity.sessionInputEnabled).toBe(expected);
  },
);

it.each([
  { canManageDelegations: true, expected: true },
  { canManageDelegations: false, expected: undefined },
  { canManageDelegations: undefined, expected: undefined },
])(
  'propagates canManageDelegations only as an optional true flag ($canManageDelegations)',
  async ({ canManageDelegations, expected }) => {
    const schema = teamCollaboration.GetActivityResponseSchema;
    const bytes = toBinary(schema, create(schema, canManageDelegations === undefined ? {} : { canManageDelegations }));
    vi.stubGlobal(
      'fetch',
      vi
        .fn<typeof fetch>()
        .mockResolvedValueOnce(
          new Response(Uint8Array.from(bytes), { headers: { 'content-type': 'application/proto' } }),
        ),
    );

    const activity = await activityClient('current').getActivity('shop', 'checkout', new AbortController().signal);
    expect(activity.canManageDelegations).toBe(expected);
  },
);

function workRequest(overrides: Partial<HandoffRequestedWork> = {}): HandoffRequestedWork {
  return {
    roleId: 'reviewer',
    budget: 42n,
    requiredCapabilities: ['payments.test'],
    ...overrides,
  };
}

function readActivity(entry: Omit<HandoffEntry, 'automaticWorkStatus'> & { automaticWorkStatus?: string }) {
  const schema = teamCollaboration.GetActivityResponseSchema;
  const bytes = toBinary(schema, create(schema, { entries: [entry] }));
  vi.stubGlobal(
    'fetch',
    vi
      .fn<typeof fetch>()
      .mockResolvedValueOnce(
        new Response(Uint8Array.from(bytes), { headers: { 'content-type': 'application/proto' } }),
      ),
  );
  return activityClient('current').getActivity('shop', 'checkout', new AbortController().signal);
}

it('preserves a legacy handoff without requested terms', async () => {
  const activity = await readActivity(privateRequest());
  expect(activity.entries).toEqual([privateRequest()]);
  expect(activity.entries[0]).not.toHaveProperty('requestedWork');
});

it.each([workRequest({ budget: 9007199254740995n }), workRequest({ requiredCapabilities: [] })])(
  'reads requested terms without inferring authorization',
  async (requestedWork) => {
    const input = privateRequest({ requestedWork });
    const activity = await readActivity(input);
    expect(activity.entries).toEqual([input]);
    expect(activity.canManageWork).toBe(false);
    expect(activity.canControl).toBe(false);
  },
);

it.each([
  { name: 'reply metadata', requestedWork: workRequest(), replyTo: 'msg-private-0' },
  { name: 'non-opaque role', requestedWork: workRequest({ roleId: ' bad' }) },
  { name: 'empty role', requestedWork: workRequest({ roleId: '' }) },
  { name: 'non-positive budget', requestedWork: workRequest({ budget: 0n }) },
  { name: 'duplicate capabilities', requestedWork: workRequest({ requiredCapabilities: ['review', 'review'] }) },
  {
    name: 'too many capabilities',
    requestedWork: workRequest({
      requiredCapabilities: Array.from({ length: 17 }, (_, i) => `cap-${i}`),
    }),
  },
  { name: 'non-opaque capability', requestedWork: workRequest({ requiredCapabilities: ['bad\nid'] }) },
  { name: 'empty capability', requestedWork: workRequest({ requiredCapabilities: [''] }) },
])('rejects invalid requested work for $name', async ({ requestedWork, replyTo }) => {
  await expect(readActivity(privateRequest({ requestedWork, replyTo: replyTo ?? '' }))).rejects.toMatchObject({
    code: Code.DataLoss,
  });
});

it('preserves a verified automatic task id on private activity', async () => {
  const input = privateRequest({ automaticTaskId, requestedWork: workRequest() });
  const activity = await readActivity(input);
  expect(activity.entries).toEqual([input]);
  expect(activity.entries[0]).toMatchObject({ automaticTaskId });
});

it('omits an absent automatic task id without inventing one', async () => {
  const activity = await readActivity(privateRequest({ automaticTaskId: '' }));
  expect(activity.entries[0]).not.toHaveProperty('automaticTaskId');
});

it.each([
  { name: 'uppercase hex', automaticTaskId: 'A'.repeat(32) },
  { name: 'short id', automaticTaskId: 'a'.repeat(31) },
  { name: 'long id', automaticTaskId: 'a'.repeat(33) },
  { name: 'non-hex', automaticTaskId: 'g'.repeat(32) },
  { name: 'reply metadata', automaticTaskId, replyTo: 'msg-private-0' },
])('rejects invalid automatic task id for $name', async ({ automaticTaskId: id, replyTo }) => {
  await expect(
    readActivity(privateRequest({ automaticTaskId: id, requestedWork: workRequest(), replyTo: replyTo ?? '' })),
  ).rejects.toMatchObject({
    code: Code.DataLoss,
  });
});

it('rejects automatic work on a named handoff', async () => {
  await expect(readActivity(privateRequest({ automaticTaskId }))).rejects.toMatchObject({ code: Code.DataLoss });
});

it.each([
  'offered',
  'claimed',
  'lease_expired',
  'completed',
  'cancelled',
  'retries_exhausted',
  'delivery_failed',
] as const)('preserves verified automatic work status %s', async (automaticWorkStatus: AutomaticWorkStatus) => {
  const input = privateRequest({ automaticTaskId, requestedWork: workRequest(), automaticWorkStatus });
  const activity = await readActivity(input);
  expect(activity.entries).toEqual([input]);
  expect(activity.entries[0]).toMatchObject({ automaticTaskId, automaticWorkStatus });
});

it('omits an absent automatic work status without inventing one', async () => {
  const input = privateRequest({ automaticTaskId, requestedWork: workRequest() });
  const activity = await readActivity(input);
  expect(activity.entries[0]).not.toHaveProperty('automaticWorkStatus');
});

it.each([
  {
    name: 'without automatic task',
    entry: privateRequest({ requestedWork: workRequest(), automaticWorkStatus: 'offered' }),
  },
  {
    name: 'without requested work',
    entry: privateRequest({ automaticTaskId, automaticWorkStatus: 'claimed' }),
  },
  {
    name: 'reply metadata',
    entry: privateRequest({
      automaticTaskId,
      requestedWork: workRequest(),
      replyTo: 'msg-private-0',
      automaticWorkStatus: 'completed',
    }),
  },
])('rejects invalid automatic work status for $name', async ({ entry }) => {
  await expect(readActivity(entry)).rejects.toMatchObject({ code: Code.DataLoss });
});

it.each([
  { name: 'empty status', automaticWorkStatus: '' },
  { name: 'unknown status', automaticWorkStatus: 'missing' },
])('rejects an explicitly present $name', async ({ automaticWorkStatus }) => {
  const entry = { ...privateRequest({ automaticTaskId, requestedWork: workRequest() }), automaticWorkStatus };
  await expect(readActivity(entry)).rejects.toMatchObject({ code: Code.DataLoss });
});

it('preserves a verified forward link in a binary activity response', async () => {
  const input = privateRequest({ forwardedFrom: 'implementation-reply' });
  expect((await readActivity(input)).entries).toEqual([input]);
});

it.each([
  { forwardedFrom: '' },
  { forwardedFrom: ' bad' },
  { forwardedFrom: 'msg-private-1' },
  { forwardedFrom: 'prior', replyTo: 'other' },
])('rejects invalid activity forward metadata %o', async (fields) => {
  await expect(readActivity(privateRequest(fields))).rejects.toMatchObject({ code: Code.DataLoss });
});

it('omits absent automatic turn usage without inventing counts', async () => {
  const activity = await readActivity(privateRequest());
  expect(activity.entries[0]).not.toHaveProperty('reservedTurns');
  expect(activity.entries[0]).not.toHaveProperty('turnLimit');
});

it.each([
  { reservedTurns: 0, turnLimit: 3 },
  { reservedTurns: 1, turnLimit: 3 },
  { reservedTurns: 3, turnLimit: 3 },
  { reservedTurns: 0, turnLimit: 1 },
])('preserves verified automatic turn usage %o', async (turns) => {
  const input = privateRequest(turns);
  const activity = await readActivity(input);
  expect(activity.entries).toEqual([input]);
  expect(activity.entries[0]).toMatchObject(turns);
});

it('preserves verified turn usage on a reply without Work terms', async () => {
  const input = privateRequest({
    handoffId: 'reply-1',
    replyTo: 'msg-private-1',
    status: 'queued',
    reservedTurns: 2,
    turnLimit: 3,
  });
  const activity = await readActivity(input);
  expect(activity.entries).toEqual([input]);
  expect(activity.canManageWork).toBe(false);
});

it.each([
  { name: 'reserved only', reservedTurns: 1 },
  { name: 'limit only', turnLimit: 3 },
  { name: 'zero limit', reservedTurns: 0, turnLimit: 0 },
  { name: 'reserved above limit', reservedTurns: 4, turnLimit: 3 },
])('rejects incomplete or invalid automatic turn usage for $name', async ({ name: _name, ...fields }) => {
  await expect(readActivity(privateRequest(fields))).rejects.toMatchObject({ code: Code.DataLoss });
});

it('labels retirement-ready and retired distinctly from acknowledgment and cancellation', () => {
  expect(handoffStatusLabel('retirement_ready')).toBe('Ready to retire');
  expect(handoffStatusLabel('retired')).toBe('Retired');
  expect(handoffStatusLabel('retired')).not.toBe(handoffStatusLabel('acknowledged'));
  expect(handoffStatusLabel('retired')).not.toBe(handoffStatusLabel('cancelled'));
  expect(handoffStatusLabel('turns_exhausted')).toBe('No automatic turns remaining');
});

it('labels turn-retry statuses distinctly from exhaustion and retirement', () => {
  expect(handoffStatusLabel('turn_retry_ready')).toBe('Waiting for retry approval');
  expect(handoffStatusLabel('turn_retry_approved')).toBe('Next attempt authorized');
  expect(handoffStatusLabel('turn_reserved')).toBe('Turn reserved');
  expect(handoffStatusLabel('turn_retry_ready')).not.toBe(handoffStatusLabel('turns_exhausted'));
  expect(handoffStatusLabel('turn_retry_ready')).not.toBe(handoffStatusLabel('retirement_ready'));
  expect(handoffStatusLabel('turn_retry_approved')).not.toBe(handoffStatusLabel('turn_retry_ready'));
  expect(handoffStatusLabel('turn_reserved')).not.toBe(handoffStatusLabel('queued'));
});

it('allows retire only for an exhausted original retirement_ready handoff without Work', () => {
  const eligible = privateRequest({
    status: 'retirement_ready',
    replyTo: '',
    reservedTurns: 3,
    turnLimit: 3,
  });
  expect(canRetireHandoff(eligible)).toBe(true);
  expect(canRetireHandoff({ ...eligible, status: 'turns_exhausted' })).toBe(false);
  expect(canRetireHandoff({ ...eligible, status: 'retired' })).toBe(false);
  expect(canRetireHandoff({ ...eligible, replyTo: 'msg-prior' })).toBe(false);
  expect(canRetireHandoff({ ...eligible, reservedTurns: 2 })).toBe(false);
  expect(canRetireHandoff({ ...eligible, reservedTurns: 0, turnLimit: 0 })).toBe(false);
  expect(canRetireHandoff({ ...eligible, requestedWork: workRequest() })).toBe(false);
  expect(canRetireHandoff({ ...eligible, automaticTaskId, requestedWork: workRequest() })).toBe(false);
  const { reservedTurns: _reserved, turnLimit: _limit, ...withoutTurns } = eligible;
  expect(canRetireHandoff(withoutTurns)).toBe(false);
});

it.each([
  { reservedTurns: 1, action: 'approve_turn_2' as const },
  { reservedTurns: 2, action: 'approve_turn_3' as const },
])(
  'maps turn_retry_ready with reservedTurns $reservedTurns of 3 to $action for any message',
  ({ reservedTurns, action }) => {
    const original = privateRequest({
      status: 'turn_retry_ready',
      replyTo: '',
      reservedTurns,
      turnLimit: 3,
    });
    const reply = privateRequest({
      status: 'turn_retry_ready',
      replyTo: 'msg-prior',
      reservedTurns,
      turnLimit: 3,
    });
    const role = privateRequest({
      status: 'turn_retry_ready',
      replyTo: '',
      reservedTurns,
      turnLimit: 3,
      requestedWork: workRequest(),
    });
    expect(turnRetryAction(original)).toBe(action);
    expect(turnRetryAction(reply)).toBe(action);
    expect(turnRetryAction(role)).toBe(action);
  },
);

it.each([
  { name: 'wrong status', status: 'turn_retry_approved', reservedTurns: 1, turnLimit: 3 },
  { name: 'turn reserved', status: 'turn_reserved', reservedTurns: 1, turnLimit: 3 },
  { name: 'exhausted', status: 'turns_exhausted', reservedTurns: 1, turnLimit: 3 },
  { name: 'zero reserved', status: 'turn_retry_ready', reservedTurns: 0, turnLimit: 3 },
  { name: 'fully reserved', status: 'turn_retry_ready', reservedTurns: 3, turnLimit: 3 },
  { name: 'other limit', status: 'turn_retry_ready', reservedTurns: 1, turnLimit: 2 },
] as const)('refuses turn retry approval for $name', ({ name: _name, ...fields }) => {
  const entry = privateRequest({ replyTo: 'msg-prior', ...fields });
  expect(turnRetryAction(entry)).toBeUndefined();
});

it('refuses turn retry approval when the turn pair is missing', () => {
  const entry = privateRequest({ status: 'turn_retry_ready', replyTo: 'msg-prior' });
  const { reservedTurns: _reserved, turnLimit: _limit, ...withoutTurns } = entry;
  expect(turnRetryAction(withoutTurns)).toBeUndefined();
});

function activityEntries(count: number, id = (i: number) => `msg-${i}`) {
  return Array.from({ length: count }, (_, i) =>
    privateRequest({
      handoffId: id(i),
      timestampMs: 1_700_000_000_000n - BigInt(i),
    }),
  );
}

function activityResponse(entries: ReturnType<typeof privateRequest>[], nextBeforeHandoffId?: string) {
  const schema = teamCollaboration.GetActivityResponseSchema;
  return new Response(
    Uint8Array.from(
      toBinary(
        schema,
        create(schema, {
          entries,
          ...(nextBeforeHandoffId !== undefined ? { nextBeforeHandoffId } : {}),
        }),
      ),
    ),
    { headers: { 'content-type': 'application/proto' } },
  );
}

it('omits a continuation cursor on the initial page for older hosts', async () => {
  const request = vi.fn<typeof fetch>().mockResolvedValueOnce(activityResponse(activityEntries(3)));
  vi.stubGlobal('fetch', request);
  const activity = await activityClient('current').getActivity('shop', 'checkout', new AbortController().signal);
  expect(activity.entries).toHaveLength(3);
  expect(activity).not.toHaveProperty('nextBeforeHandoffId');
  const [url, init] = request.mock.calls[0]!;
  expect(url).toBe(window.location.origin + '/trogonai.teams.v1alpha1.TeamCollaborationService/GetActivity');
  expect(init?.cache).toBe('no-store');
  const headers = new Headers(init?.headers);
  expect(headers.get('trogonai-session')).toBe('current');
  expect(headers.has('authorization')).toBe(false);
  const wire = fromBinary(teamCollaboration.GetActivityRequestSchema, init?.body as Uint8Array);
  expect(wire).toMatchObject({
    projectId: { value: 'shop' },
    teamId: { value: 'checkout' },
  });
  expect(isFieldSet(wire, teamCollaboration.GetActivityRequestSchema.field.beforeHandoffId)).toBe(false);
});

it('sends the exclusive cursor and preserves a verified full-page continuation', async () => {
  const entries = activityEntries(100);
  const nextBeforeHandoffId = entries.at(-1)!.handoffId;
  const request = vi.fn<typeof fetch>().mockResolvedValueOnce(activityResponse(entries, nextBeforeHandoffId));
  vi.stubGlobal('fetch', request);
  const beforeHandoffId = 'msg-visible';
  const activity = await activityClient('current').getActivity(
    'shop',
    'checkout',
    new AbortController().signal,
    beforeHandoffId,
  );
  expect(activity.nextBeforeHandoffId).toBe(nextBeforeHandoffId);
  expect(activity.entries).toHaveLength(100);
  const wire = fromBinary(teamCollaboration.GetActivityRequestSchema, request.mock.calls[0]![1]?.body as Uint8Array);
  expect(wire.beforeHandoffId).toBe(beforeHandoffId);
  expect(isFieldSet(wire, teamCollaboration.GetActivityRequestSchema.field.beforeHandoffId)).toBe(true);
});

it('rejects empty or oversized activity cursors before calling the host', async () => {
  const request = vi.fn<typeof fetch>();
  vi.stubGlobal('fetch', request);
  const client = activityClient('current');
  const signal = new AbortController().signal;
  await expect(client.getActivity('shop', 'checkout', signal, '')).rejects.toMatchObject({
    code: Code.InvalidArgument,
  });
  for (const cursor of ['a'.repeat(129), 'space here', 'é', 'line\nbreak']) {
    await expect(client.getActivity('shop', 'checkout', signal, cursor)).rejects.toMatchObject({
      code: Code.InvalidArgument,
    });
  }
  expect(request).not.toHaveBeenCalled();
});

it('discards oversized pages, short pages with a cursor, mismatched cursors, repeats and duplicates', async () => {
  const request = vi.fn<typeof fetch>();
  vi.stubGlobal('fetch', request);
  const client = activityClient('current');
  const signal = new AbortController().signal;
  const full = activityEntries(100);
  const oldest = full.at(-1)!.handoffId;
  for (const reply of [
    activityResponse(activityEntries(101)),
    activityResponse(activityEntries(3), 'msg-2'),
    activityResponse(full, 'msg-other'),
    activityResponse([...full.slice(0, 99), privateRequest({ handoffId: 'invalid token' })], 'invalid token'),
    activityResponse(full, ''),
    activityResponse([...full.slice(0, 99), privateRequest({ handoffId: 'msg-visible' })], 'msg-visible'),
    activityResponse([...activityEntries(99), privateRequest({ handoffId: 'msg-0' })]),
  ]) {
    request.mockResolvedValueOnce(reply);
    await expect(client.getActivity('shop', 'checkout', signal, 'msg-visible')).rejects.toMatchObject({
      code: Code.DataLoss,
    });
  }
  // A full page without a cursor stays valid for hosts that have exactly 100 rows.
  request.mockResolvedValueOnce(activityResponse(full));
  const exactPage = await client.getActivity('shop', 'checkout', signal);
  expect(exactPage.entries).toHaveLength(100);
  expect(exactPage).not.toHaveProperty('nextBeforeHandoffId');
  // A matching exclusive cursor on a full page is accepted.
  request.mockResolvedValueOnce(activityResponse(full, oldest));
  await expect(client.getActivity('shop', 'checkout', signal, 'msg-visible')).resolves.toMatchObject({
    nextBeforeHandoffId: oldest,
  });
});

const lead = 'agent:quinn';
const implementer = 'agent:remy';
const reviewer = 'agent:sage';
const reviewHandoffId = 'msg-forward-1';

function reviewCycleEntries(overrides: Partial<Record<number, Partial<HandoffEntry>>> = {}): HandoffEntry[] {
  const base: HandoffEntry[] = [
    privateRequest({
      handoffId: 'msg-request-1',
      senderAgentId: lead,
      recipientAgentId: implementer,
      status: 'acknowledged',
      replyTo: '',
      revision: 1n,
      timestampMs: 1_700_000_000_001n,
    }),
    privateRequest({
      handoffId: 'msg-reply-1',
      senderAgentId: implementer,
      recipientAgentId: lead,
      status: 'acknowledged',
      replyTo: 'msg-request-1',
      revision: 1n,
      timestampMs: 1_700_000_000_002n,
    }),
    privateRequest({
      handoffId: reviewHandoffId,
      senderAgentId: lead,
      recipientAgentId: reviewer,
      status: 'acknowledged',
      replyTo: '',
      revision: 1n,
      timestampMs: 1_700_000_000_003n,
      forwardedFrom: 'msg-reply-1',
      automaticTaskId,
      automaticWorkStatus: 'completed',
      requestedWork: workRequest({ roleId: 'reviewer', budget: 3n, requiredCapabilities: ['verify'] }),
    }),
    privateRequest({
      handoffId: 'msg-reply-2',
      senderAgentId: reviewer,
      recipientAgentId: lead,
      status: 'acknowledged',
      replyTo: reviewHandoffId,
      revision: 1n,
      timestampMs: 1_700_000_000_004n,
    }),
    privateRequest({
      handoffId: 'msg-forward-2',
      senderAgentId: lead,
      recipientAgentId: implementer,
      status: 'acknowledged',
      replyTo: '',
      revision: 1n,
      timestampMs: 1_700_000_000_005n,
      forwardedFrom: 'msg-reply-2',
    }),
    privateRequest({
      handoffId: 'msg-reply-3',
      senderAgentId: implementer,
      recipientAgentId: lead,
      status: 'acknowledged',
      replyTo: 'msg-forward-2',
      revision: 1n,
      timestampMs: 1_700_000_000_006n,
    }),
  ];
  return base.map((entry, index) => ({ ...entry, ...overrides[index] }));
}

function reviewCycleResponse(entries: HandoffEntry[]) {
  const schema = teamCollaboration.GetReviewCycleResponseSchema;
  return new Response(Uint8Array.from(toBinary(schema, create(schema, { entries }))), {
    headers: { 'content-type': 'application/proto' },
  });
}

it('rejects empty or malformed review cycle anchors before calling the host', async () => {
  const request = vi.fn<typeof fetch>();
  vi.stubGlobal('fetch', request);
  const client = activityClient('current');
  for (const reviewHandoffId of ['', 'a'.repeat(129), 'space here', 'é', 'line\nbreak']) {
    await expect(
      client.getReviewCycle!({ project: 'shop.eu', teamId: 'checkout.*', reviewHandoffId }),
    ).rejects.toMatchObject({ code: Code.InvalidArgument });
  }
  expect(request).not.toHaveBeenCalled();
});

it('reads a verified review cycle using the selected session without inferring order from timestamps', async () => {
  const entries = reviewCycleEntries({
    // Deliberately scramble timestamps relative to causal order.
    0: { timestampMs: 9_000n },
    1: { timestampMs: 1n },
    2: { timestampMs: 8_000n },
    3: { timestampMs: 2n },
    4: { timestampMs: 7_000n },
    5: { timestampMs: 3n },
  });
  const request = vi.fn<typeof fetch>().mockResolvedValueOnce(reviewCycleResponse(entries));
  vi.stubGlobal('fetch', request);
  const page = await activityClient('current').getReviewCycle!({
    project: 'shop.eu',
    teamId: 'checkout.*',
    reviewHandoffId,
  });
  expect(page).toEqual(entries);
  expect(page.map((entry) => entry.handoffId)).toEqual([
    'msg-request-1',
    'msg-reply-1',
    reviewHandoffId,
    'msg-reply-2',
    'msg-forward-2',
    'msg-reply-3',
  ]);
  expect(page[2]).toMatchObject({
    forwardedFrom: 'msg-reply-1',
    automaticWorkStatus: 'completed',
    automaticTaskId,
  });
  expect(page[4]).toMatchObject({ forwardedFrom: 'msg-reply-2' });
  const agents = new Set(page.flatMap((entry) => [entry.senderAgentId, entry.recipientAgentId]));
  expect([...agents].sort()).toEqual([implementer, lead, reviewer].sort());
  const [url, init] = request.mock.calls[0]!;
  expect(url).toBe(window.location.origin + '/trogonai.teams.v1alpha1.TeamCollaborationService/GetReviewCycle');
  expect(init?.cache).toBe('no-store');
  const headers = new Headers(init?.headers);
  expect(headers.get('trogonai-session')).toBe('current');
  expect(headers.has('authorization')).toBe(false);
  const wire = fromBinary(teamCollaboration.GetReviewCycleRequestSchema, init?.body as Uint8Array);
  expect(wire).toMatchObject({
    projectId: { value: 'shop.eu' },
    teamId: { value: 'checkout.*' },
    reviewHandoffId,
  });
});

it.each([
  {
    name: 'wrong length',
    entries: () => reviewCycleEntries().slice(0, 5),
  },
  {
    name: 'duplicate handoff id',
    entries: () =>
      reviewCycleEntries({
        5: { handoffId: 'msg-request-1', replyTo: 'msg-forward-2' },
      }),
  },
  {
    name: 'non-acknowledged status',
    entries: () => reviewCycleEntries({ 5: { status: 'queued' } }),
  },
  {
    name: 'anchor mismatch',
    entries: () => reviewCycleEntries({ 2: { handoffId: 'msg-other-review' } }),
  },
  {
    name: 'original is a reply',
    entries: () => reviewCycleEntries({ 0: { replyTo: 'msg-prior' } }),
  },
  {
    name: 'implementation replyTo mismatch',
    entries: () => reviewCycleEntries({ 1: { replyTo: 'msg-other' } }),
  },
  {
    name: 'review missing completed work',
    entries: () =>
      reviewCycleEntries({
        2: { automaticWorkStatus: 'claimed' },
      }),
  },
  {
    name: 'review forwardedFrom mismatch',
    entries: () => reviewCycleEntries({ 2: { forwardedFrom: 'msg-request-1' } }),
  },
  {
    name: 'revision forwardedFrom mismatch',
    entries: () => reviewCycleEntries({ 4: { forwardedFrom: 'msg-reply-1' } }),
  },
  {
    name: 'feedback replyTo mismatch',
    entries: () => reviewCycleEntries({ 3: { replyTo: 'msg-reply-1' } }),
  },
  {
    name: 'final replyTo mismatch',
    entries: () => reviewCycleEntries({ 5: { replyTo: reviewHandoffId } }),
  },
  {
    name: 'reused implementer as reviewer',
    entries: () =>
      reviewCycleEntries({
        2: { recipientAgentId: implementer },
        3: { senderAgentId: implementer, recipientAgentId: lead },
      }),
  },
  {
    name: 'revision to the wrong agent',
    entries: () =>
      reviewCycleEntries({
        4: { recipientAgentId: reviewer },
        5: { senderAgentId: reviewer, recipientAgentId: lead },
      }),
  },
  {
    name: 'malformed final reply ID',
    entries: () =>
      reviewCycleEntries({
        5: { handoffId: 'invalid token' },
      }),
  },
])('discards malformed review cycle pages for $name', async ({ entries }) => {
  const request = vi.fn<typeof fetch>().mockResolvedValueOnce(reviewCycleResponse(entries()));
  vi.stubGlobal('fetch', request);
  await expect(
    activityClient('current').getReviewCycle!({
      project: 'shop.eu',
      teamId: 'checkout.*',
      reviewHandoffId,
    }),
  ).rejects.toMatchObject({ code: Code.DataLoss });
});
