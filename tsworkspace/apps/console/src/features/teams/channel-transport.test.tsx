import { create, fromBinary, toBinary } from '@bufbuild/protobuf';
import { Code } from '@connectrpc/connect';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { teamChannel as wire } from '@trogonai/proto';
import { afterEach, expect, it, vi } from 'vitest';

import { CHANNEL_READ_LIMIT, channelClient } from './channel-client';
import { TeamChannelPanel } from './channel-panel';

const input = { project: 'shop', teamId: 'checkout', channelId: 'reviews' };
const scope = { projectId: { value: 'shop' }, teamId: { value: 'checkout' }, channelId: 'reviews' };
const teamScope = { projectId: { value: 'shop' }, teamId: { value: 'checkout' } };
const service = window.location.origin + '/trogonai.teams.v1alpha1.TeamChannelService/';
const post = { messageId: 'a', sender: 'agent:remy', text: 'Reviewed', revision: 3n };

function response(bytes: Uint8Array) {
  return new Response(Uint8Array.from(bytes), { headers: { 'content-type': 'application/proto' } });
}

function page(revision: bigint, joined = true) {
  return response(
    toBinary(
      wire.ReadChannelResponseSchema,
      create(wire.ReadChannelResponseSchema, {
        joined,
        revision,
        cursor: joined ? 2n : 0n,
        posts: [post],
      }),
    ),
  );
}

function listed(
  channels: Array<{
    channelId: string;
    revision: bigint;
    joined?: boolean;
    archived?: boolean;
    unreadPosts?: number;
  }> = [{ channelId: 'reviews', revision: 3n, joined: true }],
  nextAfterChannelId = '',
) {
  return response(
    toBinary(
      wire.ListChannelsResponseSchema,
      create(wire.ListChannelsResponseSchema, {
        channels: channels.map((channel) =>
          create(wire.ChannelSummarySchema, {
            channelId: channel.channelId,
            revision: channel.revision,
            joined: channel.joined ?? false,
            archived: channel.archived ?? false,
            ...(channel.unreadPosts !== undefined ? { unreadPosts: channel.unreadPosts } : {}),
          }),
        ),
        ...(nextAfterChannelId ? { nextAfterChannelId } : {}),
      }),
    ),
  );
}

function listRequest(afterChannelId = '') {
  return create(wire.ListChannelsRequestSchema, {
    ...teamScope,
    pageSize: 128,
    ...(afterChannelId ? { afterChannelId } : {}),
  });
}

afterEach(() => vi.unstubAllGlobals());

it('lists, reads and posts over session-bound Connect and drops stale content on a changed session', async () => {
  const send = response(
    toBinary(
      wire.PostToChannelResponseSchema,
      create(wire.PostToChannelResponseSchema, { revision: 4n, messageId: 'b' }),
    ),
  );
  const request = vi
    .fn<typeof fetch>()
    .mockResolvedValueOnce(listed([{ channelId: 'reviews', revision: 3n, joined: true, unreadPosts: 1 }]))
    .mockResolvedValueOnce(page(3n))
    .mockResolvedValueOnce(send)
    .mockResolvedValueOnce(new Response(null, { status: 409, headers: { 'TrogonAI-Session': 'mismatch' } }))
    .mockResolvedValueOnce(listed([{ channelId: 'reviews', revision: 4n, joined: true, unreadPosts: 2 }]));
  vi.stubGlobal('fetch', request);
  const expired = vi.fn();
  render(
    <QueryClientProvider client={new QueryClient()}>
      <TeamChannelPanel tag="verified" project={input.project} teamId={input.teamId} onUnauthenticated={expired} />
    </QueryClientProvider>,
  );
  expect(await screen.findByRole('button', { name: 'reviews' })).toBeVisible();
  fireEvent.click(screen.getByRole('button', { name: 'reviews' }));
  expect(await screen.findByText('Reviewed')).toBeVisible();
  fireEvent.change(screen.getByLabelText('Message'), { target: { value: 'Acknowledged' } });
  fireEvent.click(screen.getByRole('button', { name: 'Send' }));
  await waitFor(() => expect(expired).toHaveBeenCalledOnce());
  expect(screen.queryByText('Reviewed')).toBeNull();
  expect(screen.queryByLabelText(/unread post/)).toBeNull();
  expect(request.mock.calls.map(([path]) => path)).toEqual([
    service + 'ListChannels',
    service + 'ReadChannel',
    service + 'PostToChannel',
    service + 'ReadChannel',
    service + 'ListChannels',
  ]);
  for (const [, init] of request.mock.calls) {
    expect(init).toMatchObject({ method: 'POST', credentials: 'same-origin', redirect: 'error', cache: 'no-store' });
    const headers = new Headers(init?.headers);
    expect(headers.get('trogonai-session')).toBe('verified');
    expect(headers.has('authorization')).toBe(false);
  }
  expect(fromBinary(wire.ListChannelsRequestSchema, request.mock.calls[0][1]!.body as Uint8Array)).toEqual(
    listRequest(),
  );
  expect(fromBinary(wire.ReadChannelRequestSchema, request.mock.calls[1][1]!.body as Uint8Array)).toEqual(
    create(wire.ReadChannelRequestSchema, { ...scope, limit: 32 }),
  );
  expect(fromBinary(wire.PostToChannelRequestSchema, request.mock.calls[2][1]!.body as Uint8Array)).toMatchObject({
    ...scope,
    expectedRevision: 3n,
    text: 'Acknowledged',
    requestId: expect.any(String),
  });
});

it('rejects posts outside membership, out-of-range post revisions and invalid channel summaries', async () => {
  vi.stubGlobal(
    'fetch',
    vi
      .fn()
      .mockResolvedValueOnce(page(3n, false))
      .mockResolvedValueOnce(page(2n))
      .mockResolvedValueOnce(
        response(
          toBinary(
            wire.ListChannelsResponseSchema,
            create(wire.ListChannelsResponseSchema, {
              channels: [create(wire.ChannelSummarySchema, { channelId: '', revision: 1n })],
            }),
          ),
        ),
      )
      .mockResolvedValueOnce(
        response(
          toBinary(
            wire.ListChannelsResponseSchema,
            create(wire.ListChannelsResponseSchema, {
              channels: [
                create(wire.ChannelSummarySchema, { channelId: 'dup', revision: 1n }),
                create(wire.ChannelSummarySchema, { channelId: 'dup', revision: 2n }),
              ],
            }),
          ),
        ),
      )
      .mockResolvedValueOnce(
        response(
          toBinary(
            wire.ListChannelsResponseSchema,
            create(wire.ListChannelsResponseSchema, {
              channels: [create(wire.ChannelSummarySchema, { channelId: 'zero', revision: 0n })],
            }),
          ),
        ),
      ),
  );
  const client = channelClient('verified');
  await expect(client.readChannel(input)).rejects.toMatchObject({ code: Code.DataLoss });
  await expect(client.readChannel(input)).rejects.toMatchObject({ code: Code.DataLoss });
  await expect(client.listChannels(input)).rejects.toMatchObject({ code: Code.DataLoss });
  await expect(client.listChannels(input)).rejects.toMatchObject({ code: Code.DataLoss });
  await expect(client.listChannels(input)).rejects.toMatchObject({ code: Code.DataLoss });
});

function capacityPage(
  postCapacity: wire.ChannelPostCapacity,
  overrides: { joined?: boolean; archived?: boolean; posts?: Array<typeof post> } = {},
) {
  return response(
    toBinary(
      wire.ReadChannelResponseSchema,
      create(wire.ReadChannelResponseSchema, {
        joined: overrides.joined ?? true,
        archived: overrides.archived ?? false,
        revision: 3n,
        cursor: overrides.joined === false ? 0n : 2n,
        posts: overrides.posts ?? (overrides.joined === false ? [] : [post]),
        postCapacity,
      }),
    ),
  );
}

it.each([
  [wire.ChannelPostCapacity.AVAILABLE, 'available'],
  [wire.ChannelPostCapacity.LOW, 'low'],
  [wire.ChannelPostCapacity.EXHAUSTED, 'exhausted'],
] as const)('maps joined-open post capacity %s to %s', async (wireValue, band) => {
  vi.stubGlobal('fetch', vi.fn().mockResolvedValueOnce(capacityPage(wireValue)));
  await expect(channelClient('verified').readChannel(input)).resolves.toMatchObject({ postCapacity: band });
});

it('omits post capacity when an older host leaves the field unset', async () => {
  vi.stubGlobal('fetch', vi.fn().mockResolvedValueOnce(page(3n)));
  const snapshot = await channelClient('verified').readChannel(input);
  expect(snapshot).not.toHaveProperty('postCapacity');
});

it('carries successorChannelId for archived reads including unjoined readers', async () => {
  const reply = create(wire.ReadChannelResponseSchema, {
    joined: false,
    archived: true,
    revision: 9n,
    cursor: 0n,
    posts: [],
    successorChannelId: 'reviews-2',
  });
  vi.stubGlobal('fetch', vi.fn().mockResolvedValueOnce(response(toBinary(wire.ReadChannelResponseSchema, reply))));
  await expect(channelClient('verified').readChannel(input)).resolves.toEqual({
    revision: 9n,
    joined: false,
    archived: true,
    cursor: 0n,
    posts: [],
    successorChannelId: 'reviews-2',
  });
});

it('omits successorChannelId when an older host leaves the field unset', async () => {
  const reply = create(wire.ReadChannelResponseSchema, {
    joined: true,
    archived: true,
    revision: 9n,
    cursor: 2n,
    posts: [post],
  });
  vi.stubGlobal('fetch', vi.fn().mockResolvedValueOnce(response(toBinary(wire.ReadChannelResponseSchema, reply))));
  const snapshot = await channelClient('verified').readChannel(input);
  expect(snapshot).not.toHaveProperty('successorChannelId');
});

it('projects recoveryAvailable at the history ceiling when capacity is absent or exhausted', async () => {
  const ceiling = create(wire.ReadChannelResponseSchema, {
    joined: true,
    archived: false,
    revision: 4096n,
    cursor: 2n,
    posts: [{ ...post, revision: 4096n, messageId: 'final' }],
    recoveryAvailable: true,
  });
  const exhausted = create(wire.ReadChannelResponseSchema, {
    joined: true,
    archived: false,
    revision: 12288n,
    cursor: 2n,
    posts: [{ ...post, revision: 4095n, messageId: 'mid' }],
    postCapacity: wire.ChannelPostCapacity.EXHAUSTED,
    recoveryAvailable: true,
  });
  vi.stubGlobal(
    'fetch',
    vi
      .fn()
      .mockResolvedValueOnce(response(toBinary(wire.ReadChannelResponseSchema, ceiling)))
      .mockResolvedValueOnce(response(toBinary(wire.ReadChannelResponseSchema, exhausted))),
  );
  const client = channelClient('verified');
  await expect(client.readChannel(input)).resolves.toMatchObject({
    revision: 4096n,
    recoveryAvailable: true,
  });
  await expect(client.readChannel(input)).resolves.toMatchObject({
    revision: 12288n,
    recoveryAvailable: true,
    postCapacity: 'exhausted',
  });
});

it('omits recoveryAvailable when an older host leaves the field unset at the hard limit', async () => {
  const reply = create(wire.ReadChannelResponseSchema, {
    joined: true,
    revision: 4096n,
    cursor: 2n,
    posts: [{ ...post, revision: 4096n, messageId: 'final' }],
  });
  vi.stubGlobal('fetch', vi.fn().mockResolvedValueOnce(response(toBinary(wire.ReadChannelResponseSchema, reply))));
  const snapshot = await channelClient('verified').readChannel(input);
  expect(snapshot).not.toHaveProperty('recoveryAvailable');
});

it('rejects recoveryAvailable outside the protected window or when posts can still fit', async () => {
  const cases = [
    { joined: true, revision: 4097n, cursor: 2n, posts: [{ ...post, revision: 4097n }], recoveryAvailable: true },
    { joined: true, revision: 4097n, cursor: 4097n, posts: [], recoveryAvailable: true },
    {
      joined: true,
      archived: false,
      revision: 4095n,
      cursor: 2n,
      posts: [post],
      recoveryAvailable: true,
    },
    {
      joined: true,
      archived: false,
      revision: 12289n,
      cursor: 2n,
      posts: [{ ...post, revision: 5000n, messageId: 'late' }],
      postCapacity: wire.ChannelPostCapacity.EXHAUSTED,
      recoveryAvailable: true,
    },
    {
      joined: true,
      archived: false,
      revision: 4096n,
      cursor: 2n,
      posts: [{ ...post, revision: 4096n, messageId: 'final' }],
      postCapacity: wire.ChannelPostCapacity.AVAILABLE,
      recoveryAvailable: true,
    },
    {
      joined: true,
      archived: false,
      revision: 4096n,
      cursor: 2n,
      posts: [{ ...post, revision: 4096n, messageId: 'final' }],
      postCapacity: wire.ChannelPostCapacity.LOW,
      recoveryAvailable: true,
    },
    {
      joined: true,
      archived: false,
      revision: 9007199254740993n,
      cursor: 2n,
      posts: [post],
      recoveryAvailable: true,
    },
  ];
  const request = vi.fn<typeof fetch>();
  for (const fields of cases) {
    request.mockResolvedValueOnce(
      response(toBinary(wire.ReadChannelResponseSchema, create(wire.ReadChannelResponseSchema, fields))),
    );
  }
  vi.stubGlobal('fetch', request);
  const client = channelClient('verified');
  for (let attempt = 0; attempt < cases.length; attempt++) {
    await expect(client.readChannel(input)).rejects.toMatchObject({ code: Code.DataLoss });
  }
});

it('preserves very large non-recovery channel fixtures', async () => {
  const reply = create(wire.ReadChannelResponseSchema, {
    joined: true,
    revision: 9007199254740993n,
    cursor: 2n,
    posts: [post],
  });
  vi.stubGlobal('fetch', vi.fn().mockResolvedValueOnce(response(toBinary(wire.ReadChannelResponseSchema, reply))));
  const snapshot = await channelClient('verified').readChannel(input);
  expect(snapshot).toMatchObject({
    revision: 9007199254740993n,
    joined: true,
    archived: false,
    cursor: 2n,
    posts: [{ revision: 3n, messageId: 'a', sender: 'agent:remy', text: 'Reviewed' }],
  });
  expect(snapshot).not.toHaveProperty('recoveryAvailable');
  expect(snapshot).not.toHaveProperty('postCapacity');
});

it.each([
  { joined: true, archived: false, cursor: 2n, posts: [post], successorChannelId: 'reviews-2' },
  { joined: true, archived: true, cursor: 2n, posts: [post], successorChannelId: 'reviews' },
  { joined: true, archived: true, cursor: 2n, posts: [post], successorChannelId: '' },
  { joined: true, archived: true, cursor: 2n, posts: [post], successorChannelId: ' reviews-2' },
])('rejects invalid successorChannelId metadata %#', async (fields) => {
  const reply = create(wire.ReadChannelResponseSchema, { revision: 9n, ...fields });
  vi.stubGlobal('fetch', vi.fn().mockResolvedValueOnce(response(toBinary(wire.ReadChannelResponseSchema, reply))));
  await expect(channelClient('verified').readChannel(input)).rejects.toMatchObject({ code: Code.DataLoss });
});

it('prepares rotation through Connect and returns both observed revisions', async () => {
  const request = vi
    .fn<typeof fetch>()
    .mockResolvedValueOnce(
      response(
        toBinary(
          wire.PrepareChannelRotationResponseSchema,
          create(wire.PrepareChannelRotationResponseSchema, { revision: 3n, successorRevision: 7n }),
        ),
      ),
    );
  vi.stubGlobal('fetch', request);
  await expect(
    channelClient('verified').prepareChannelRotation({
      ...input,
      expectedRevision: 3n,
      successorChannelId: 'reviews-2',
    }),
  ).resolves.toEqual({ revision: 3n, successorRevision: 7n });
  expect(request.mock.calls.map(([path]) => path)).toEqual([service + 'PrepareChannelRotation']);
  expect(fromBinary(wire.PrepareChannelRotationRequestSchema, request.mock.calls[0][1]!.body as Uint8Array)).toEqual(
    create(wire.PrepareChannelRotationRequestSchema, {
      ...scope,
      expectedRevision: 3n,
      successorChannelId: 'reviews-2',
    }),
  );
});

it.each([{ revision: 2n, successorRevision: 7n }, { revision: 3n, successorRevision: 0n }, { revision: 3n }])(
  'rejects prepareChannelRotation replies with mismatched or missing revisions %#',
  async (fields) => {
    vi.stubGlobal(
      'fetch',
      vi
        .fn()
        .mockResolvedValueOnce(
          response(
            toBinary(
              wire.PrepareChannelRotationResponseSchema,
              create(wire.PrepareChannelRotationResponseSchema, fields),
            ),
          ),
        ),
    );
    await expect(
      channelClient('verified').prepareChannelRotation({
        ...input,
        expectedRevision: 3n,
        successorChannelId: 'reviews-2',
      }),
    ).rejects.toMatchObject({ code: Code.DataLoss });
  },
);

it('rotates through Connect with both source and successor revisions', async () => {
  const request = vi
    .fn<typeof fetch>()
    .mockResolvedValueOnce(
      response(toBinary(wire.RotateChannelResponseSchema, create(wire.RotateChannelResponseSchema, { revision: 4n }))),
    );
  vi.stubGlobal('fetch', request);
  await expect(
    channelClient('verified').rotateChannel({
      ...input,
      expectedRevision: 3n,
      successorChannelId: 'reviews-2',
      successorRevision: 7n,
    }),
  ).resolves.toEqual({ revision: 4n });
  expect(request.mock.calls.map(([path]) => path)).toEqual([service + 'RotateChannel']);
  expect(fromBinary(wire.RotateChannelRequestSchema, request.mock.calls[0][1]!.body as Uint8Array)).toEqual(
    create(wire.RotateChannelRequestSchema, {
      ...scope,
      expectedRevision: 3n,
      successorChannelId: 'reviews-2',
      successorRevision: 7n,
    }),
  );
});

it('carries joined unread counts including zero and archived membership', async () => {
  vi.stubGlobal(
    'fetch',
    vi.fn().mockResolvedValueOnce(
      listed([
        { channelId: 'alpha', revision: 5n, joined: true, unreadPosts: 2 },
        { channelId: 'beta', revision: 3n, joined: true, archived: true, unreadPosts: 0 },
        { channelId: 'gamma', revision: 4n, joined: false },
      ]),
    ),
  );
  await expect(channelClient('verified').listChannels({ project: 'shop', teamId: 'checkout' })).resolves.toEqual([
    { channelId: 'alpha', revision: 5n, joined: true, archived: false, unreadPosts: 2 },
    { channelId: 'beta', revision: 3n, joined: true, archived: true, unreadPosts: 0 },
    { channelId: 'gamma', revision: 4n, joined: false, archived: false },
  ]);
});

it('omits unread counts when an older host leaves the field unset', async () => {
  vi.stubGlobal('fetch', vi.fn().mockResolvedValueOnce(listed([{ channelId: 'reviews', revision: 3n, joined: true }])));
  const [summary] = await channelClient('verified').listChannels({ project: 'shop', teamId: 'checkout' });
  expect(summary).not.toHaveProperty('unreadPosts');
});

it.each([
  { channelId: 'unjoined-zero', revision: 5n, joined: false, archived: false, unreadPosts: 0 },
  { channelId: 'unjoined', revision: 5n, joined: false, archived: false, unreadPosts: 1 },
  { channelId: 'full', revision: 5n, joined: true, archived: false, unreadPosts: 4 },
  { channelId: 'fresh', revision: 2n, joined: true, archived: false, unreadPosts: 1 },
  { channelId: 'closed', revision: 3n, joined: true, archived: true, unreadPosts: 1 },
  { channelId: 'missing-archive', revision: 5n, joined: true, unreadPosts: 1 },
])('rejects invalid unread metadata for $channelId', async (channel) => {
  const reply = create(wire.ListChannelsResponseSchema, { channels: [channel] });
  vi.stubGlobal('fetch', vi.fn().mockResolvedValueOnce(response(toBinary(wire.ListChannelsResponseSchema, reply))));
  await expect(channelClient('verified').listChannels({ project: 'shop', teamId: 'checkout' })).rejects.toMatchObject({
    code: Code.DataLoss,
  });
});

it('rejects unspecified, unknown or contradictory post capacity values', async () => {
  const unknown = create(wire.ReadChannelResponseSchema, {
    joined: true,
    revision: 3n,
    cursor: 2n,
    posts: [post],
    postCapacity: wire.ChannelPostCapacity.AVAILABLE,
  });
  const missingArchive = response(toBinary(wire.ReadChannelResponseSchema, unknown));
  unknown.archived = false;
  unknown.postCapacity = 99 as wire.ChannelPostCapacity;
  vi.stubGlobal(
    'fetch',
    vi
      .fn()
      .mockResolvedValueOnce(missingArchive)
      .mockResolvedValueOnce(capacityPage(wire.ChannelPostCapacity.UNSPECIFIED))
      .mockResolvedValueOnce(response(toBinary(wire.ReadChannelResponseSchema, unknown)))
      .mockResolvedValueOnce(capacityPage(wire.ChannelPostCapacity.LOW, { joined: false, posts: [] }))
      .mockResolvedValueOnce(capacityPage(wire.ChannelPostCapacity.LOW, { archived: true })),
  );
  const client = channelClient('verified');
  for (let attempt = 0; attempt < 5; attempt++) {
    await expect(client.readChannel(input)).rejects.toMatchObject({ code: Code.DataLoss });
  }
});

it('sends the last displayed post as an exclusive continuation over Connect', async () => {
  const request = vi.fn<typeof fetch>().mockResolvedValueOnce(page(4n));
  vi.stubGlobal('fetch', request);
  await channelClient('verified').readChannel({ ...input, afterRevision: 2n });
  expect(fromBinary(wire.ReadChannelRequestSchema, request.mock.calls[0][1]!.body as Uint8Array)).toMatchObject({
    ...scope,
    afterRevision: 2n,
  });
});

it.each([1, undefined])('rejects posts beyond the requested or default page size (%s)', async (limit) => {
  const size = limit ?? CHANNEL_READ_LIMIT;
  const posts = Array.from({ length: size + 1 }, (_, i) => ({
    ...post,
    messageId: String(i),
    revision: 3n + BigInt(i),
  }));
  const reply = create(wire.ReadChannelResponseSchema, {
    joined: true,
    revision: 3n + BigInt(size),
    cursor: 2n,
    posts,
  });
  const request = vi
    .fn<typeof fetch>()
    .mockResolvedValueOnce(response(toBinary(wire.ReadChannelResponseSchema, reply)));
  vi.stubGlobal('fetch', request);
  await expect(
    channelClient('verified').readChannel({ ...input, ...(limit === undefined ? {} : { limit }) }),
  ).rejects.toMatchObject({ code: Code.DataLoss });
  expect(fromBinary(wire.ReadChannelRequestSchema, request.mock.calls[0][1]!.body as Uint8Array).limit).toBe(size);
});

it('rejects repeated posts and regressions in the channel revision', async () => {
  vi.stubGlobal(
    'fetch',
    vi
      .fn()
      .mockResolvedValueOnce(page(3n))
      .mockResolvedValueOnce(
        response(
          toBinary(
            wire.ReadChannelResponseSchema,
            create(wire.ReadChannelResponseSchema, {
              joined: true,
              revision: 9n,
              cursor: 2n,
              posts: [{ ...post, revision: 4n, messageId: 'b', text: 'Later' }],
            }),
          ),
        ),
      )
      .mockResolvedValueOnce(
        response(
          toBinary(
            wire.ReadChannelResponseSchema,
            create(wire.ReadChannelResponseSchema, {
              joined: true,
              revision: 2n,
              cursor: 2n,
              posts: [],
            }),
          ),
        ),
      ),
  );
  const client = channelClient('verified');
  await expect(client.readChannel({ ...input, afterRevision: 3n })).rejects.toMatchObject({ code: Code.DataLoss });
  await expect(client.readChannel({ ...input, afterRevision: 3n })).resolves.toMatchObject({
    cursor: 2n,
    posts: [{ revision: 4n, messageId: 'b' }],
  });
  await expect(client.readChannel({ ...input, afterRevision: 3n })).rejects.toMatchObject({ code: Code.DataLoss });
});

it.each([' ops', 'ops\nname', 'é'.repeat(65)])('rejects invalid channel IDs in discovery', async (channelId) => {
  vi.stubGlobal('fetch', vi.fn().mockResolvedValueOnce(listed([{ channelId, revision: 1n }])));
  await expect(channelClient('verified').listChannels({ project: 'shop', teamId: 'checkout' })).rejects.toMatchObject({
    code: Code.DataLoss,
  });
});

it('pages channel discovery until the exclusive cursor ends', async () => {
  const request = vi
    .fn<typeof fetch>()
    .mockResolvedValueOnce(listed([{ channelId: 'alpha', revision: 1n }], 'alpha'))
    .mockResolvedValueOnce(
      listed([
        { channelId: 'beta', revision: 2n },
        { channelId: 'gamma', revision: 3n },
      ]),
    );
  vi.stubGlobal('fetch', request);
  await expect(channelClient('verified').listChannels({ project: 'shop', teamId: 'checkout' })).resolves.toEqual([
    { channelId: 'alpha', revision: 1n, joined: false, archived: false },
    { channelId: 'beta', revision: 2n, joined: false, archived: false },
    { channelId: 'gamma', revision: 3n, joined: false, archived: false },
  ]);
  expect(request).toHaveBeenCalledTimes(2);
  expect(fromBinary(wire.ListChannelsRequestSchema, request.mock.calls[0][1]!.body as Uint8Array)).toEqual(
    listRequest(),
  );
  expect(fromBinary(wire.ListChannelsRequestSchema, request.mock.calls[1][1]!.body as Uint8Array)).toEqual(
    listRequest('alpha'),
  );
});

it('rejects duplicate, non-advancing or malformed channel page boundaries without partial results', async () => {
  const request = vi
    .fn<typeof fetch>()
    .mockResolvedValueOnce(listed([], 'alpha'))
    .mockResolvedValueOnce(listed([{ channelId: 'alpha', revision: 1n }], 'beta'))
    .mockResolvedValueOnce(
      listed([
        { channelId: 'b', revision: 1n },
        { channelId: 'a', revision: 2n },
      ]),
    )
    .mockResolvedValueOnce(listed([{ channelId: 'alpha', revision: 1n }], 'alpha'))
    .mockResolvedValueOnce(listed([{ channelId: 'alpha', revision: 2n }]))
    .mockResolvedValueOnce(listed([{ channelId: 'beta', revision: 1n }], 'beta'))
    .mockResolvedValueOnce(listed([{ channelId: 'alpha', revision: 2n }]));
  vi.stubGlobal('fetch', request);
  const client = channelClient('verified');
  for (let index = 0; index < 5; index++) {
    await expect(client.listChannels({ project: 'shop', teamId: 'checkout' })).rejects.toMatchObject({
      code: Code.DataLoss,
    });
  }
  expect(request).toHaveBeenCalledTimes(7);
});

it('rejects discovery that does not finish within the page budget', async () => {
  const request = vi.fn<typeof fetch>();
  for (let index = 0; index < 32; index++) {
    const id = `c${index.toString().padStart(3, '0')}`;
    request.mockResolvedValueOnce(listed([{ channelId: id, revision: 1n }], id));
  }
  vi.stubGlobal('fetch', request);
  await expect(channelClient('verified').listChannels({ project: 'shop', teamId: 'checkout' })).rejects.toMatchObject({
    code: Code.DataLoss,
  });
  expect(request).toHaveBeenCalledTimes(32);
});

it('aborts or fails channel discovery without returning earlier pages', async () => {
  const abort = new AbortController();
  abort.abort();
  await expect(
    channelClient('verified').listChannels({ project: 'shop', teamId: 'checkout', signal: abort.signal }),
  ).rejects.toMatchObject({ code: Code.Canceled });

  const request = vi
    .fn<typeof fetch>()
    .mockResolvedValueOnce(listed([{ channelId: 'alpha', revision: 1n }], 'alpha'))
    .mockRejectedValueOnce(new TypeError('offline'));
  vi.stubGlobal('fetch', request);
  await expect(channelClient('verified').listChannels({ project: 'shop', teamId: 'checkout' })).rejects.toMatchObject({
    code: Code.Unknown,
    rawMessage: 'offline',
  });
  expect(request).toHaveBeenCalledTimes(2);
});

it('uses the host UTF-8 order across the supplementary character boundary', async () => {
  const rows = [
    { channelId: '\uE000', revision: 1n },
    { channelId: '\u{10000}', revision: 2n },
  ];
  vi.stubGlobal('fetch', vi.fn().mockResolvedValueOnce(listed(rows)));
  await expect(channelClient('verified').listChannels({ project: 'shop', teamId: 'checkout' })).resolves.toMatchObject(
    rows,
  );
});

it('collects 4096 summaries in 32 requests and does not return a partial directory after revocation', async () => {
  const request = vi.fn<typeof fetch>();
  for (let page = 0; page < 32; page++) {
    const rows = Array.from({ length: 128 }, (_, offset) => ({
      channelId: 'room-' + String(page * 128 + offset).padStart(4, '0'),
      revision: 1n,
    }));
    request.mockResolvedValueOnce(listed(rows, page === 31 ? undefined : rows.at(-1)?.channelId));
  }
  vi.stubGlobal('fetch', request);
  const client = channelClient('verified');
  const input = { project: 'shop', teamId: 'checkout' };
  const directory = await client.listChannels(input);
  expect(directory).toHaveLength(4096);
  expect(directory.at(-1)?.channelId).toBe('room-4095');
  expect(request).toHaveBeenCalledTimes(32);
  request
    .mockResolvedValueOnce(listed([{ channelId: 'room-0000', revision: 1n }], 'room-0000'))
    .mockResolvedValueOnce(new Response(null, { status: 403 }));
  await expect(client.listChannels(input)).rejects.toMatchObject({ code: Code.PermissionDenied });
});
