import { create, fromBinary, toBinary } from '@bufbuild/protobuf';
import { Code } from '@connectrpc/connect';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { teamChannel as wire } from '@trogonai/proto';
import { afterEach, expect, it, vi } from 'vitest';

import { channelClient } from './channel-client';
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
  channels: Array<{ channelId: string; revision: bigint; joined?: boolean; archived?: boolean }> = [
    { channelId: 'reviews', revision: 3n, joined: true },
  ],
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
          }),
        ),
      }),
    ),
  );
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
    .mockResolvedValueOnce(listed())
    .mockResolvedValueOnce(page(3n))
    .mockResolvedValueOnce(send)
    .mockResolvedValueOnce(new Response(null, { status: 409, headers: { 'TrogonAI-Session': 'mismatch' } }));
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
  expect(request.mock.calls.map(([path]) => path)).toEqual([
    service + 'ListChannels',
    service + 'ReadChannel',
    service + 'PostToChannel',
    service + 'ReadChannel',
  ]);
  for (const [, init] of request.mock.calls) {
    expect(init).toMatchObject({ method: 'POST', credentials: 'same-origin', redirect: 'error', cache: 'no-store' });
    const headers = new Headers(init?.headers);
    expect(headers.get('trogonai-session')).toBe('verified');
    expect(headers.has('authorization')).toBe(false);
  }
  expect(fromBinary(wire.ListChannelsRequestSchema, request.mock.calls[0][1]!.body as Uint8Array)).toEqual(
    create(wire.ListChannelsRequestSchema, teamScope),
  );
  expect(fromBinary(wire.ReadChannelRequestSchema, request.mock.calls[1][1]!.body as Uint8Array)).toEqual(
    create(wire.ReadChannelRequestSchema, scope),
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

it.each([' ops', 'ops\nname', 'é'.repeat(65)])('rejects invalid channel IDs in discovery', async (channelId) => {
  vi.stubGlobal('fetch', vi.fn().mockResolvedValueOnce(listed([{ channelId, revision: 1n }])));
  await expect(channelClient('verified').listChannels({ project: 'shop', teamId: 'checkout' })).rejects.toMatchObject({
    code: Code.DataLoss,
  });
});
