import { create, fromBinary, toBinary } from '@bufbuild/protobuf';
import { Code } from '@connectrpc/connect';
import { teamCollaboration } from '@trogonai/proto';
import { afterEach, expect, it, vi } from 'vitest';

import { activityClient } from './activity-client';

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
