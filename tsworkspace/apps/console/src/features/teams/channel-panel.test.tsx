import { Code, ConnectError } from '@connectrpc/connect';
import { onlineManager, QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';

import type { ChannelClient, ChannelPost, ChannelSnapshot, ChannelSummary } from './channel-client';
import { CHANNEL_READ_LIMIT, MAX_CHANNEL_TEXT_BYTES } from './channel-client';
import { TeamChannelPanel } from './channel-panel';

const projectId = 'shop.eu';
const teamId = 'checkout.*';
const channelId = 'releases';

function snapshot(overrides: Partial<ChannelSnapshot> = {}): ChannelSnapshot {
  return {
    revision: 9007199254740993n,
    joined: true,
    archived: false,
    cursor: 2n,
    posts: [
      {
        revision: 5n,
        messageId: 'msg-1',
        sender: 'agent:quinn',
        text: 'Ship the patch',
        mentions: ['agent:remy'],
      },
    ],
    ...overrides,
  };
}

function summary(overrides: Partial<ChannelSummary> = {}): ChannelSummary {
  return {
    channelId,
    revision: 9007199254740993n,
    joined: true,
    archived: false,
    ...overrides,
  };
}

function mockClient(partial: Partial<ChannelClient> = {}): ChannelClient {
  return {
    listChannels: vi.fn(async () => [summary()]),
    readChannel: vi.fn(async () => snapshot()),
    createChannel: vi.fn(async () => ({ revision: 1n })),
    joinChannel: vi.fn(async () => ({ revision: 3n })),
    leaveChannel: vi.fn(async () => ({ revision: 4n })),
    archiveChannel: vi.fn(async () => ({ revision: 6n })),
    prepareChannelRotation: vi.fn(async ({ expectedRevision }: { expectedRevision: bigint }) => ({
      revision: expectedRevision,
      successorRevision: 4n,
    })),
    rotateChannel: vi.fn(async () => ({ revision: 6n })),
    postToChannel: vi.fn(async () => ({ revision: 7n, messageId: 'msg-2' })),
    advanceReaderCursor: vi.fn(async () => ({ revision: 8n })),
    ...partial,
  };
}

function page({
  client = mockClient(),
  project = projectId,
  team = teamId,
  onUnauthenticated = vi.fn(),
}: {
  client?: ChannelClient;
  project?: string;
  team?: string;
  onUnauthenticated?: () => void;
} = {}) {
  return (
    <QueryClientProvider client={new QueryClient()}>
      <TeamChannelPanel
        project={project}
        teamId={team}
        tag="current"
        onUnauthenticated={onUnauthenticated}
        client={client}
      />
    </QueryClientProvider>
  );
}

async function openChannel(client: ChannelClient, id = channelId) {
  render(page({ client }));
  fireEvent.change(screen.getByLabelText('Channel ID'), { target: { value: id } });
  fireEvent.click(screen.getByRole('button', { name: 'Read channel' }));
  await screen.findByRole('list', { name: 'Channel posts' });
}

afterEach(() => {
  vi.restoreAllMocks();
  onlineManager.setOnline(true);
  expect(window.localStorage.length).toBe(0);
  expect(window.sessionStorage.length).toBe(0);
});

it('discovers channels with membership and archive status before selection', async () => {
  const client = mockClient({
    listChannels: vi.fn(async () => [
      summary({ channelId: 'releases', joined: true, archived: false, revision: 3n }),
      summary({ channelId: 'ops', joined: false, archived: true, revision: 9n }),
    ]),
  });
  render(page({ client }));
  const discovered = await screen.findByRole('list', { name: 'Discovered channels' });
  expect(client.listChannels).toHaveBeenCalledWith(expect.objectContaining({ project: projectId, teamId }));
  expect(within(discovered).getByRole('button', { name: 'releases' })).toBeVisible();
  expect(within(discovered).getByRole('button', { name: 'ops' })).toBeVisible();
  expect(within(discovered).getByText('rev 3')).toBeVisible();
  expect(within(discovered).getByText('rev 9')).toBeVisible();
  expect(within(discovered).getByText('Joined')).toBeVisible();
  expect(within(discovered).getByText('Archived')).toBeVisible();
  expect(screen.getByLabelText('Channel ID')).toHaveValue('');
  expect(screen.queryByRole('list', { name: 'Channel posts' })).toBeNull();
});

it('selects a discovered channel while preserving manual ID entry', async () => {
  const client = mockClient({
    listChannels: vi.fn(async () => [summary({ channelId: 'releases' }), summary({ channelId: 'ops' })]),
    readChannel: vi.fn(async (input) =>
      snapshot({
        posts: [
          {
            revision: 5n,
            messageId: `msg-${input.channelId}`,
            sender: 'agent:quinn',
            text: `In ${input.channelId}`,
            mentions: [],
          },
        ],
      }),
    ),
  });
  render(page({ client }));
  fireEvent.click(await screen.findByRole('button', { name: 'releases' }));
  expect(await screen.findByText('In releases')).toBeVisible();
  expect(screen.getByLabelText('Channel ID')).toHaveValue('releases');
  fireEvent.change(screen.getByLabelText('Channel ID'), { target: { value: 'manual' } });
  fireEvent.click(screen.getByRole('button', { name: 'Read channel' }));
  expect(await screen.findByText('In manual')).toBeVisible();
  expect(screen.getByLabelText('Channel ID')).toHaveValue('manual');
});

it('shows the selected channel and its sender, message ID and mentions', async () => {
  const client = mockClient();
  await openChannel(client);
  expect(client.readChannel).toHaveBeenCalledWith(expect.objectContaining({ project: projectId, teamId, channelId }));
  const list = screen.getByRole('list', { name: 'Channel posts' });
  expect(within(list).getByText('Ship the patch')).toBeVisible();
  expect(within(list).getByText('agent:quinn')).toBeVisible();
  expect(within(list).getByText(/msg-1/)).toBeVisible();
  expect(within(list).getByText(/Mentions agent:remy/)).toBeVisible();
  expect(screen.getAllByText(/Joined/).length).toBeGreaterThan(0);
});

it('warns when post capacity is low without inventing a capacity value', async () => {
  const client = mockClient({
    readChannel: vi.fn(async () => snapshot({ postCapacity: 'low' })),
  });
  await openChannel(client);
  expect(screen.getByText('This channel has room for at most 16 more posts.')).toBeVisible();
  expect(screen.queryByText(/available/i)).toBeNull();
  fireEvent.change(screen.getByLabelText('Message'), { target: { value: 'Still room' } });
  expect(screen.getByRole('button', { name: 'Send' })).toBeEnabled();
});

it('guides readers when post capacity is exhausted and blocks only new posts', async () => {
  const client = mockClient({
    readChannel: vi.fn(async () => snapshot({ postCapacity: 'exhausted' })),
  });
  await openChannel(client);
  expect(screen.getByText(/No new posts fit/)).toBeVisible();
  fireEvent.change(screen.getByLabelText('Message'), { target: { value: 'Too late' } });
  expect(screen.getByRole('button', { name: 'Send' })).toBeDisabled();
  expect(screen.getByRole('button', { name: 'Reply to agent:quinn' })).toBeDisabled();
  expect(screen.getByRole('button', { name: 'Leave' })).toBeEnabled();
  expect(screen.getByRole('button', { name: 'Archive' })).toBeEnabled();
  expect(screen.getByRole('button', { name: 'Mark read through 5' })).toBeEnabled();
  expect(client.postToChannel).not.toHaveBeenCalled();
});

it('keeps legacy history readable at the hard limit without offering impossible changes', async () => {
  const client = mockClient({
    readChannel: vi.fn(async ({ afterRevision }) =>
      snapshot({
        revision: 4096n,
        posts: afterRevision ? [] : snapshot().posts,
      }),
    ),
  });
  await openChannel(client);
  expect(screen.getByText(/4,096-event limit/)).toBeVisible();
  expect(screen.queryByRole('region', { name: 'Channel rotation' })).toBeNull();
  for (const name of ['Archive', 'Choose successor', 'Leave', 'Mark read through 5']) {
    expect(screen.queryByRole('button', { name })).toBeNull();
  }
  fireEvent.change(screen.getByLabelText('Message'), { target: { value: 'Draft' } });
  expect(screen.getByRole('button', { name: 'Send' })).toBeDisabled();
  fireEvent.click(screen.getByRole('button', { name: 'Next unread page' }));
  expect(await screen.findByText('No posts in this channel view.')).toBeVisible();
  expect(client.advanceReaderCursor).not.toHaveBeenCalled();
});

it('keeps recovery exits, archive and successor while blocking joins and fresh posts', async () => {
  const client = mockClient({
    readChannel: vi.fn(async () =>
      snapshot({
        revision: 4096n,
        recoveryAvailable: true,
        postCapacity: 'exhausted',
        posts: [{ revision: 4096n, messageId: 'msg-final', sender: 'agent:quinn', text: 'Final', mentions: [] }],
      }),
    ),
    listChannels: vi.fn(async () => [summary({ revision: 4096n }), summary({ channelId: 'releases-2', revision: 4n })]),
  });
  await openChannel(client);
  expect(screen.getByText(/If you leave, you cannot rejoin/)).toBeVisible();
  expect(screen.queryByText(/4,096-event limit/)).toBeNull();
  expect(screen.getByRole('region', { name: 'Channel rotation' })).toBeVisible();
  expect(screen.getByRole('button', { name: 'Leave' })).toBeEnabled();
  expect(screen.getByRole('button', { name: 'Archive' })).toBeEnabled();
  expect(screen.getByRole('button', { name: /Check releases-2/ })).toBeEnabled();
  expect(screen.getByRole('button', { name: 'Mark read through 4096' })).toBeEnabled();
  expect(screen.queryByRole('button', { name: 'Join' })).toBeNull();
  fireEvent.change(screen.getByLabelText('Message'), { target: { value: 'Too late' } });
  expect(screen.getByRole('button', { name: 'Send' })).toBeDisabled();
  expect(screen.getByRole('button', { name: 'Reply to agent:quinn' })).toBeDisabled();
  expect(client.joinChannel).not.toHaveBeenCalled();
  expect(client.postToChannel).not.toHaveBeenCalled();
});

it('lets an unjoined administrator recover a full channel without joining', async () => {
  const client = mockClient({
    readChannel: vi.fn(async () =>
      snapshot({
        revision: 4096n,
        joined: false,
        cursor: 0n,
        posts: [],
        recoveryAvailable: true,
      }),
    ),
    listChannels: vi.fn(async () => [
      summary({ joined: false, revision: 4096n }),
      summary({ channelId: 'next', revision: 4n }),
    ]),
  });
  render(page({ client }));
  fireEvent.click(await screen.findByRole('button', { name: channelId }));
  expect(await screen.findByText(/No one can join or post here/)).toBeVisible();
  expect(screen.queryByText(/If you leave, you cannot rejoin/)).toBeNull();
  expect(screen.queryByRole('button', { name: 'Join' })).toBeNull();
  expect(screen.queryByRole('button', { name: 'Leave' })).toBeNull();
  expect(screen.getByRole('button', { name: 'Archive' })).toBeEnabled();
  fireEvent.click(screen.getByRole('button', { name: 'Check next' }));
  expect(await screen.findByRole('button', { name: 'Confirm rotate at rev 4096' })).toBeEnabled();
  expect(client.joinChannel).not.toHaveBeenCalled();
  expect(client.rotateChannel).not.toHaveBeenCalled();
});

it('defers recovery mark-read until the final page, including an empty continuation', async () => {
  let marked = false;
  const firstPost = {
    revision: 10n,
    messageId: 'msg-1',
    sender: 'agent:quinn',
    text: 'Earlier page',
    mentions: [] as string[],
  };
  const finalPost = {
    revision: 4090n,
    messageId: 'msg-2',
    sender: 'agent:remy',
    text: 'Last post',
    mentions: [] as string[],
  };
  const client = mockClient({
    advanceReaderCursor: vi.fn(async () => {
      marked = true;
      return { revision: 4097n };
    }),
    readChannel: vi.fn(async ({ afterRevision }) => {
      if (marked)
        return snapshot({
          revision: 4097n,
          cursor: 4090n,
          posts: [],
          recoveryAvailable: true,
          postCapacity: 'exhausted',
        });
      if (afterRevision === 4090n) {
        return snapshot({
          revision: 4096n,
          cursor: 2n,
          posts: [],
          recoveryAvailable: true,
          postCapacity: 'exhausted',
        });
      }
      if (afterRevision === 10n) {
        return snapshot({
          revision: 4096n,
          cursor: 2n,
          posts: [finalPost],
          recoveryAvailable: true,
          postCapacity: 'exhausted',
        });
      }
      return snapshot({
        revision: 4096n,
        cursor: 2n,
        posts: [firstPost],
        recoveryAvailable: true,
        postCapacity: 'exhausted',
      });
    }),
  });
  await openChannel(client);
  expect(screen.getByText('Earlier page')).toBeVisible();
  expect(screen.queryByRole('button', { name: 'Mark read through 10' })).toBeNull();
  fireEvent.click(screen.getByRole('button', { name: 'Next unread page' }));
  expect(await screen.findByText('Last post')).toBeVisible();
  expect(screen.queryByRole('button', { name: 'Mark read through 4090' })).toBeNull();
  fireEvent.click(screen.getByRole('button', { name: 'Next unread page' }));
  expect(await screen.findByText('No posts in this channel view.')).toBeVisible();
  expect(screen.getByRole('button', { name: 'Mark read through 4090' })).toBeEnabled();
  fireEvent.click(screen.getByRole('button', { name: 'Mark read through 4090' }));
  await waitFor(() =>
    expect(client.advanceReaderCursor).toHaveBeenCalledWith(
      expect.objectContaining({ expectedRevision: 4096n, cursor: 4090n }),
    ),
  );
  await waitFor(() => expect(screen.queryByRole('button', { name: 'Mark read through 4090' })).toBeNull());
  await waitFor(() => expect(screen.getByRole('button', { name: 'Leave' })).toBeEnabled());
  fireEvent.click(screen.getByRole('button', { name: 'Leave' }));
  await waitFor(() =>
    expect(client.leaveChannel).toHaveBeenCalledWith(expect.objectContaining({ expectedRevision: 4097n })),
  );
});

it('preserves keyed post retries after recovery begins', async () => {
  const client = mockClient({
    postToChannel: vi
      .fn()
      .mockRejectedValueOnce(new ConnectError('temporary', Code.Unavailable))
      .mockResolvedValueOnce({ revision: 4096n, messageId: 'msg-2' }),
    readChannel: vi
      .fn()
      .mockResolvedValueOnce(snapshot({ revision: 4095n }))
      .mockResolvedValue(
        snapshot({
          revision: 4096n,
          posts: [],
          recoveryAvailable: true,
          postCapacity: 'exhausted',
        }),
      ),
  });
  await openChannel(client);
  fireEvent.change(screen.getByLabelText('Message'), { target: { value: 'Hold the line' } });
  fireEvent.click(screen.getByRole('button', { name: 'Send' }));
  expect(await screen.findByRole('alert')).toHaveTextContent('unavailable');
  fireEvent.click(screen.getByRole('button', { name: 'Refresh channel' }));
  expect(await screen.findByText(/To mark it as read, go to the last page first/)).toBeVisible();
  expect(screen.getByRole('button', { name: 'Send' })).toBeEnabled();
  fireEvent.click(screen.getByRole('button', { name: 'Send' }));
  await waitFor(() => expect(client.postToChannel).toHaveBeenCalledTimes(2));
  const calls = vi.mocked(client.postToChannel).mock.calls;
  expect(calls[1][0]).toEqual(calls[0][0]);
});

it('opens a recovery successor link without joining the source', async () => {
  const client = mockClient({
    readChannel: vi.fn(async (input) => {
      if (input.channelId === 'releases-2') {
        return snapshot({
          revision: 4n,
          joined: false,
          cursor: 0n,
          posts: [],
        });
      }
      return snapshot({
        revision: 4096n,
        archived: true,
        recoveryAvailable: true,
        posts: [],
        successorChannelId: 'releases-2',
      });
    }),
  });
  render(page({ client }));
  fireEvent.change(screen.getByLabelText('Channel ID'), { target: { value: channelId } });
  fireEvent.click(screen.getByRole('button', { name: 'Read channel' }));
  expect(await screen.findByRole('button', { name: /Open releases-2/ })).toBeEnabled();
  fireEvent.click(screen.getByRole('button', { name: /Open releases-2/ }));
  expect(await screen.findByRole('button', { name: 'Join' })).toBeEnabled();
  expect(client.joinChannel).not.toHaveBeenCalled();
  expect(client.postToChannel).not.toHaveBeenCalled();
});

it('expands rotation automatically on low or exhausted open channels', async () => {
  const client = mockClient({
    readChannel: vi.fn(async () => snapshot({ postCapacity: 'low' })),
    listChannels: vi.fn(async () => [summary(), summary({ channelId: 'releases-2', revision: 4n })]),
  });
  await openChannel(client);
  expect(screen.getByRole('region', { name: 'Channel rotation' })).toBeVisible();
  expect(screen.getByRole('list', { name: 'Successor candidates' })).toBeVisible();
  expect(screen.getByRole('button', { name: /Check releases-2/ })).toBeEnabled();
});

it('keeps rotation collapsed when capacity is omitted', async () => {
  const client = mockClient({
    readChannel: vi.fn(async () => snapshot()),
  });
  await openChannel(client);
  expect(screen.queryByRole('region', { name: 'Channel rotation' })).toBeNull();
});

it('lets an administrator check a successor without joining a source that has no room for a join', async () => {
  const client = mockClient({
    readChannel: vi.fn(async () => snapshot({ joined: false, cursor: 0n, posts: [], revision: 4094n })),
    listChannels: vi.fn(async () => [
      summary({ joined: false, revision: 4094n }),
      summary({ channelId: 'next', revision: 4n }),
    ]),
  });
  render(page({ client }));
  fireEvent.click(await screen.findByRole('button', { name: channelId }));
  fireEvent.click(await screen.findByRole('button', { name: 'Choose successor' }));
  fireEvent.click(screen.getByRole('button', { name: 'Check next' }));
  expect(await screen.findByRole('button', { name: 'Confirm rotate at rev 4094' })).toBeEnabled();
  expect(client.joinChannel).not.toHaveBeenCalled();
  expect(client.rotateChannel).not.toHaveBeenCalled();
  fireEvent.click(screen.getByRole('button', { name: 'Keep both open' }));
  expect(screen.queryByRole('region', { name: 'Channel rotation' })).toBeNull();
});

it('hides rotation when the channel is archived without a successor link', async () => {
  const client = mockClient({
    readChannel: vi.fn(async () => snapshot({ postCapacity: undefined, archived: true })),
  });
  await openChannel(client);
  expect(screen.queryByRole('region', { name: 'Channel rotation' })).toBeNull();
  expect(screen.queryByRole('region', { name: 'Channel successor' })).toBeNull();
  expect(screen.queryByRole('button', { name: 'Choose successor' })).toBeNull();
});

it('creates a distinct successor without selecting it, joining, or clearing drafts', async () => {
  const client = mockClient({
    readChannel: vi.fn(async () => snapshot({ postCapacity: 'exhausted' })),
    listChannels: vi.fn(async () => [summary()]),
    createChannel: vi.fn(async () => ({ revision: 1n })),
  });
  await openChannel(client);
  fireEvent.change(screen.getByLabelText('Message'), { target: { value: 'Keep drafting' } });
  fireEvent.change(screen.getByLabelText('Mentions'), { target: { value: 'agent:remy' } });
  fireEvent.change(screen.getByLabelText('Successor channel ID'), { target: { value: 'releases-2' } });
  fireEvent.click(screen.getByRole('button', { name: 'Create successor' }));
  await waitFor(() =>
    expect(client.createChannel).toHaveBeenCalledWith(
      expect.objectContaining({ project: projectId, teamId, channelId: 'releases-2' }),
    ),
  );
  expect(vi.mocked(client.createChannel).mock.calls[0][0]).not.toHaveProperty('expectedRevision');
  expect(screen.getByLabelText('Channel ID')).toHaveValue(channelId);
  expect(screen.getByLabelText('Message')).toHaveValue('Keep drafting');
  expect(screen.getByLabelText('Mentions')).toHaveValue('agent:remy');
  const confirm = await screen.findByRole('button', { name: 'Confirm rotate at rev 9007199254740993' });
  await waitFor(() => expect(confirm).toBeEnabled());
  expect(client.rotateChannel).not.toHaveBeenCalled();
  fireEvent.click(confirm);
  await waitFor(() =>
    expect(client.rotateChannel).toHaveBeenCalledWith({
      project: projectId,
      teamId,
      channelId,
      expectedRevision: 9007199254740993n,
      successorChannelId: 'releases-2',
      successorRevision: 1n,
    }),
  );
  expect(client.joinChannel).not.toHaveBeenCalled();
  expect(client.leaveChannel).not.toHaveBeenCalled();
  expect(client.archiveChannel).not.toHaveBeenCalled();
  expect(client.postToChannel).not.toHaveBeenCalled();
});

it('refuses to create when the successor already exists and never auto-archives', async () => {
  const client = mockClient({
    readChannel: vi.fn(async () => snapshot({ postCapacity: 'exhausted' })),
    listChannels: vi.fn(async () => [summary(), summary({ channelId: 'releases-2', revision: 4n })]),
  });
  await openChannel(client);
  fireEvent.change(screen.getByLabelText('Message'), { target: { value: 'Still here' } });
  fireEvent.change(screen.getByLabelText('Successor channel ID'), { target: { value: 'releases-2' } });
  expect(screen.getByRole('button', { name: 'Create successor' })).toBeDisabled();
  expect(screen.queryByRole('button', { name: /Confirm rotate at rev/ })).toBeNull();
  expect(client.createChannel).not.toHaveBeenCalled();
  expect(client.archiveChannel).not.toHaveBeenCalled();
  expect(screen.getByLabelText('Message')).toHaveValue('Still here');
  expect(screen.getByText(/already exists/i)).toBeVisible();
});

it('surfaces AlreadyExists without adopting the channel or replaying mutations', async () => {
  const client = mockClient({
    readChannel: vi.fn(async () => snapshot({ postCapacity: 'low' })),
    listChannels: vi.fn(async () => [summary()]),
    createChannel: vi.fn(async () => {
      throw new ConnectError('exists', Code.AlreadyExists);
    }),
  });
  await openChannel(client);
  fireEvent.change(screen.getByLabelText('Message'), { target: { value: 'Draft stays' } });
  fireEvent.change(screen.getByLabelText('Successor channel ID'), { target: { value: 'releases-2' } });
  fireEvent.click(screen.getByRole('button', { name: 'Create successor' }));
  expect(await screen.findByText(/already exists/i)).toBeVisible();
  expect(screen.queryByRole('button', { name: /Confirm rotate at rev/ })).toBeNull();
  expect(screen.getByLabelText('Message')).toHaveValue('Draft stays');
  expect(screen.getByLabelText('Channel ID')).toHaveValue(channelId);
  expect(client.archiveChannel).not.toHaveBeenCalled();
  expect(client.joinChannel).not.toHaveBeenCalled();
});

it('drops a stale successor create after the operator leaves the source', async () => {
  let release!: (value: { revision: bigint }) => void;
  const pending = new Promise<{ revision: bigint }>((resolve) => {
    release = resolve;
  });
  const client = mockClient({
    listChannels: vi.fn(async () => [summary({ channelId: 'releases' }), summary({ channelId: 'ops' })]),
    readChannel: vi.fn(async (input) => {
      if (input.channelId === 'ops') {
        return snapshot({
          posts: [{ revision: 8n, messageId: 'msg-ops', sender: 'agent:remy', text: 'In ops', mentions: [] }],
        });
      }
      return snapshot({
        postCapacity: 'low',
        posts: [{ revision: 5n, messageId: 'msg-1', sender: 'agent:quinn', text: 'In releases', mentions: [] }],
      });
    }),
    createChannel: vi.fn(async () => pending),
  });
  render(page({ client }));
  fireEvent.click(await screen.findByRole('button', { name: 'releases' }));
  expect(await screen.findByText('In releases')).toBeVisible();
  fireEvent.change(screen.getByLabelText('Successor channel ID'), { target: { value: 'releases-2' } });
  fireEvent.click(screen.getByRole('button', { name: 'Create successor' }));
  fireEvent.click(screen.getByRole('button', { name: 'ops' }));
  expect(await screen.findByText('In ops')).toBeVisible();
  await act(async () => {
    release({ revision: 1n });
  });
  expect(screen.queryByRole('button', { name: /Confirm rotate at rev/ })).toBeNull();
  expect(screen.queryByRole('region', { name: 'Channel rotation' })).toBeNull();
  expect(screen.getByLabelText('Channel ID')).toHaveValue('ops');
});

it('checks a listed successor and confirms rotation without joining or clearing drafts', async () => {
  const client = mockClient({
    readChannel: vi.fn(async () => snapshot({ revision: 11n, postCapacity: 'low' })),
    listChannels: vi.fn(async () => [summary({ revision: 11n }), summary({ channelId: 'releases-2', revision: 3n })]),
  });
  await openChannel(client);
  fireEvent.change(screen.getByLabelText('Message'), { target: { value: 'Keep drafting' } });
  fireEvent.change(screen.getByLabelText('Mentions'), { target: { value: 'agent:remy' } });
  fireEvent.click(screen.getByRole('button', { name: /Check releases-2/ }));
  expect(await screen.findByRole('button', { name: 'Confirm rotate at rev 11' })).toBeVisible();
  expect(screen.getByLabelText('Channel ID')).toHaveValue(channelId);
  expect(client.prepareChannelRotation).toHaveBeenCalledWith({
    project: projectId,
    teamId,
    channelId,
    expectedRevision: 11n,
    successorChannelId: 'releases-2',
  });
  expect(client.readChannel).not.toHaveBeenCalledWith(expect.objectContaining({ channelId: 'releases-2' }));
  expect(screen.getByLabelText('Message')).toHaveValue('Keep drafting');
  expect(screen.getByLabelText('Mentions')).toHaveValue('agent:remy');
  expect(client.rotateChannel).not.toHaveBeenCalled();
  fireEvent.click(screen.getByRole('button', { name: 'Confirm rotate at rev 11' }));
  await waitFor(() =>
    expect(client.rotateChannel).toHaveBeenCalledWith(
      expect.objectContaining({
        channelId,
        expectedRevision: 11n,
        successorChannelId: 'releases-2',
        successorRevision: 4n,
      }),
    ),
  );
  expect(client.joinChannel).not.toHaveBeenCalled();
  expect(client.leaveChannel).not.toHaveBeenCalled();
  expect(client.archiveChannel).not.toHaveBeenCalled();
  expect(client.postToChannel).not.toHaveBeenCalled();
  expect(client.createChannel).not.toHaveBeenCalled();
});

it('shows an archived successor link for explicit navigation without auto-join or reposting', async () => {
  const client = mockClient({
    readChannel: vi.fn(async (input) => {
      if (input.channelId === 'releases-2') {
        return snapshot({
          revision: 4n,
          joined: false,
          cursor: 0n,
          posts: [],
        });
      }
      return snapshot({
        archived: true,
        successorChannelId: 'releases-2',
        posts: [{ revision: 5n, messageId: 'msg-1', sender: 'agent:quinn', text: 'Old room', mentions: [] }],
      });
    }),
    listChannels: vi.fn(async () => [
      summary({ archived: true }),
      summary({ channelId: 'releases-2', revision: 4n, joined: false }),
    ]),
  });
  await openChannel(client);
  expect(screen.getByRole('region', { name: 'Channel successor' })).toBeVisible();
  expect(screen.queryByLabelText('Message')).toBeNull();
  expect(client.joinChannel).not.toHaveBeenCalled();
  fireEvent.click(screen.getByRole('button', { name: /Open releases-2/ }));
  expect(await screen.findByRole('button', { name: 'Join' })).toBeEnabled();
  expect(screen.queryByText('Old room')).toBeNull();
  expect(screen.getByLabelText('Channel ID')).toHaveValue('releases-2');
  expect(client.joinChannel).not.toHaveBeenCalled();
  expect(client.postToChannel).not.toHaveBeenCalled();
});

it('refuses an exhausted or archived target during fresh prepare', async () => {
  const client = mockClient({
    readChannel: vi.fn(async () => snapshot({ postCapacity: 'low' })),
    prepareChannelRotation: vi.fn(async () => {
      throw new ConnectError('rotation conflict', Code.Aborted);
    }),
    listChannels: vi.fn(async () => [summary(), summary({ channelId: 'releases-2', revision: 4n })]),
  });
  await openChannel(client);
  fireEvent.change(screen.getByLabelText('Message'), { target: { value: 'Still here' } });
  fireEvent.click(screen.getByRole('button', { name: /Check releases-2/ }));
  expect(await screen.findByText(/choose a later, open channel with room/i)).toBeVisible();
  expect(screen.queryByRole('button', { name: /Confirm rotate/ })).toBeNull();
  expect(client.rotateChannel).not.toHaveBeenCalled();
  expect(screen.getByLabelText('Message')).toHaveValue('Still here');
});

it('drops a stale successor prepare after the operator leaves the source', async () => {
  type Prepared = Awaited<ReturnType<ChannelClient['prepareChannelRotation']>>;
  let release!: (value: Prepared) => void;
  const pending = new Promise<Prepared>((resolve) => {
    release = resolve;
  });
  const client = mockClient({
    listChannels: vi.fn(async () => [
      summary({ channelId: 'releases' }),
      summary({ channelId: 'ops' }),
      summary({ channelId: 'releases-2', revision: 4n }),
    ]),
    prepareChannelRotation: vi.fn(async () => pending),
    readChannel: vi.fn(async (input) => {
      if (input.channelId === 'ops') {
        return snapshot({
          posts: [{ revision: 8n, messageId: 'msg-ops', sender: 'agent:remy', text: 'In ops', mentions: [] }],
        });
      }
      return snapshot({
        postCapacity: 'low',
        posts: [{ revision: 5n, messageId: 'msg-1', sender: 'agent:quinn', text: 'In releases', mentions: [] }],
      });
    }),
  });
  render(page({ client }));
  fireEvent.click(await screen.findByRole('button', { name: 'releases' }));
  expect(await screen.findByText('In releases')).toBeVisible();
  fireEvent.change(screen.getByLabelText('Message'), { target: { value: 'draft' } });
  expect(screen.getByRole('button', { name: 'Send' })).toBeEnabled();
  fireEvent.click(screen.getByRole('button', { name: /Check releases-2/ }));
  await waitFor(() => expect(screen.getByRole('button', { name: 'Leave' })).toBeDisabled());
  for (const name of ['Create channel', 'Mark read through 5', 'Send']) {
    expect(screen.getByRole('button', { name })).toBeDisabled();
  }
  fireEvent.click(screen.getByRole('button', { name: 'ops' }));
  expect(await screen.findByText('In ops')).toBeVisible();
  await act(async () => {
    release({ revision: snapshot().revision, successorRevision: 4n });
  });
  expect(screen.queryByRole('button', { name: /Confirm rotate/ })).toBeNull();
  expect(screen.queryByRole('region', { name: 'Channel rotation' })).toBeNull();
  expect(screen.getByLabelText('Channel ID')).toHaveValue('ops');
  expect(client.rotateChannel).not.toHaveBeenCalled();
});

it('keeps the captured source revision when the live tip moves', async () => {
  const client = mockClient({
    readChannel: vi.fn(async () => snapshot({ revision: 11n, postCapacity: 'exhausted' })),
    listChannels: vi.fn(async () => [summary({ revision: 11n }), summary({ channelId: 'releases-2', revision: 4n })]),
  });
  await openChannel(client);
  fireEvent.click(screen.getByRole('button', { name: /Check releases-2/ }));
  expect(await screen.findByRole('button', { name: 'Confirm rotate at rev 11' })).toBeVisible();
  vi.mocked(client.readChannel).mockResolvedValue(snapshot({ revision: 15n, postCapacity: 'exhausted' }));
  fireEvent.click(screen.getByRole('button', { name: 'Refresh channel' }));
  expect(await screen.findByText(/Channel changed to revision 15/)).toBeVisible();
  expect(screen.getByRole('button', { name: 'Confirm rotate at rev 11' })).toBeDisabled();
  expect(client.rotateChannel).not.toHaveBeenCalled();
});

it('narrows a large directory and blocks confirmation after the target revision changes', async () => {
  const targets = Array.from({ length: 20 }, (_, index) => summary({ channelId: 'target-' + index, revision: 3n }));
  const client = mockClient({
    readChannel: vi.fn(async () => snapshot({ postCapacity: 'low' })),
    prepareChannelRotation: vi.fn(async () => ({ revision: snapshot().revision, successorRevision: 3n })),
    listChannels: vi
      .fn()
      .mockResolvedValueOnce([summary(), ...targets])
      .mockResolvedValue([summary(), summary({ channelId: 'target-19', revision: 4n })]),
  });
  await openChannel(client);
  expect(screen.getAllByRole('button', { name: /^Check target-/ })).toHaveLength(12);
  fireEvent.change(screen.getByLabelText('Successor channel ID'), { target: { value: 'target-19' } });
  fireEvent.click(screen.getByRole('button', { name: 'Check target-19' }));
  expect(await screen.findByRole('button', { name: /Confirm rotate/ })).toBeEnabled();
  fireEvent.click(screen.getByRole('button', { name: 'Refresh channel' }));
  expect(await screen.findByText(/The successor changed/)).toBeVisible();
  expect(screen.getByRole('button', { name: /Confirm rotate/ })).toBeDisabled();
  expect(client.rotateChannel).not.toHaveBeenCalled();
});

it('blocks rotation if the selected successor has since been archived', async () => {
  const client = mockClient({
    readChannel: vi.fn(async () => snapshot({ postCapacity: 'low' })),
    listChannels: vi
      .fn()
      .mockResolvedValueOnce([summary(), summary({ channelId: 'releases-2', revision: 4n })])
      .mockResolvedValue([summary(), summary({ channelId: 'releases-2', archived: true, revision: 5n })]),
  });
  await openChannel(client);
  fireEvent.click(screen.getByRole('button', { name: /Check releases-2/ }));
  expect(await screen.findByRole('button', { name: /Confirm rotate/ })).toBeVisible();
  fireEvent.click(screen.getByRole('button', { name: 'Refresh channel' }));
  expect(await screen.findByText(/selected successor was archived/i)).toBeVisible();
  expect(screen.getByRole('button', { name: /Confirm rotate/ })).toBeDisabled();
  expect(client.rotateChannel).not.toHaveBeenCalled();
});

it('keeps an uncertain prepare separate from confirmation even after discovery still lists the ID', async () => {
  const client = mockClient({
    readChannel: vi.fn(async () => snapshot({ postCapacity: 'low' })),
    prepareChannelRotation: vi.fn(async () => {
      throw new ConnectError('lost reply', Code.Unavailable);
    }),
    listChannels: vi.fn(async () => [summary(), summary({ channelId: 'releases-2', revision: 4n })]),
  });
  await openChannel(client);
  fireEvent.click(screen.getByRole('button', { name: /Check releases-2/ }));
  expect(await screen.findByText(/Successor revision could not be confirmed/i)).toBeVisible();
  expect(screen.queryByRole('button', { name: /Confirm rotate/ })).toBeNull();
  expect(client.rotateChannel).not.toHaveBeenCalled();
});

it('surfaces an uncertain rotate outcome without assuming archive succeeded', async () => {
  const client = mockClient({
    readChannel: vi.fn(async () => snapshot({ revision: 11n, postCapacity: 'exhausted' })),
    listChannels: vi.fn(async () => [summary({ revision: 11n }), summary({ channelId: 'releases-2', revision: 4n })]),
    rotateChannel: vi.fn(async () => {
      throw new ConnectError('lost reply', Code.Unavailable);
    }),
  });
  await openChannel(client);
  fireEvent.click(screen.getByRole('button', { name: /Check releases-2/ }));
  fireEvent.click(await screen.findByRole('button', { name: 'Confirm rotate at rev 11' }));
  expect(await screen.findByText(/whether rotation succeeded/i)).toBeVisible();
  expect(screen.queryByRole('region', { name: 'Channel successor' })).toBeNull();
  expect(screen.getByRole('button', { name: /Confirm rotate/ })).toBeDisabled();
  vi.mocked(client.readChannel).mockResolvedValue(
    snapshot({ revision: 12n, archived: true, successorChannelId: 'releases-2' }),
  );
  fireEvent.click(screen.getByRole('button', { name: 'Refresh channel' }));
  expect(await screen.findByRole('button', { name: 'Open releases-2' })).toBeEnabled();
  expect(client.rotateChannel).toHaveBeenCalledTimes(1);
  expect(client.archiveChannel).not.toHaveBeenCalled();
});

it('keeps an exact keyed uncertain retry sendable after exhaustion', async () => {
  const client = mockClient({
    postToChannel: vi
      .fn()
      .mockRejectedValueOnce(new ConnectError('temporary', Code.Unavailable))
      .mockResolvedValueOnce({ revision: 7n, messageId: 'msg-2' }),
    readChannel: vi
      .fn()
      .mockResolvedValueOnce(snapshot({ postCapacity: 'available' }))
      .mockResolvedValue(snapshot({ revision: 7n, posts: [], postCapacity: 'exhausted' })),
  });
  await openChannel(client);
  fireEvent.change(screen.getByLabelText('Message'), { target: { value: 'Hold the line' } });
  fireEvent.click(screen.getByRole('button', { name: 'Send' }));
  expect(await screen.findByRole('alert')).toHaveTextContent('unavailable');
  fireEvent.click(screen.getByRole('button', { name: 'Refresh channel' }));
  await screen.findByText(/No new posts fit/);
  expect(screen.getByRole('button', { name: 'Send' })).toBeEnabled();
  fireEvent.click(screen.getByRole('button', { name: 'Send' }));
  await waitFor(() => expect(client.postToChannel).toHaveBeenCalledTimes(2));
  const calls = vi.mocked(client.postToChannel).mock.calls;
  expect(calls[1][0]).toEqual(calls[0][0]);
});

it('clears a stale capacity warning when switching channels', async () => {
  const client = mockClient({
    listChannels: vi.fn(async () => [summary({ channelId: 'releases' }), summary({ channelId: 'ops' })]),
    readChannel: vi.fn(async (input) => {
      if (input.channelId === 'ops') {
        return snapshot({
          posts: [{ revision: 8n, messageId: 'msg-ops', sender: 'agent:remy', text: 'In ops', mentions: [] }],
        });
      }
      return snapshot({
        postCapacity: 'low',
        posts: [{ revision: 5n, messageId: 'msg-1', sender: 'agent:quinn', text: 'In releases', mentions: [] }],
      });
    }),
  });
  render(page({ client }));
  fireEvent.click(await screen.findByRole('button', { name: 'releases' }));
  expect(await screen.findByText(/at most 16 more posts/)).toBeVisible();
  fireEvent.click(screen.getByRole('button', { name: 'ops' }));
  expect(await screen.findByText('In ops')).toBeVisible();
  expect(screen.queryByText(/at most 16 more posts/)).toBeNull();
  expect(screen.queryByText(/No new posts fit/)).toBeNull();
});

it('clears a stale capacity warning when access is denied', async () => {
  const client = mockClient({
    readChannel: vi
      .fn()
      .mockResolvedValueOnce(snapshot({ postCapacity: 'exhausted' }))
      .mockRejectedValueOnce(new ConnectError('denied', Code.PermissionDenied)),
  });
  await openChannel(client);
  expect(screen.getByText(/No new posts fit/)).toBeVisible();
  fireEvent.click(screen.getByRole('button', { name: 'Refresh channel' }));
  expect(await screen.findByRole('alert')).toHaveTextContent('do not have access');
  expect(screen.queryByText(/No new posts fit/)).toBeNull();
  expect(screen.queryByText(/at most 16 more posts/)).toBeNull();
});

it('does not invent capacity guidance when the host omits the band', async () => {
  const client = mockClient({
    readChannel: vi.fn(async () => snapshot()),
  });
  await openChannel(client);
  expect(screen.queryByText(/at most 16 more posts/)).toBeNull();
  expect(screen.queryByText(/No new posts fit/)).toBeNull();
  expect(screen.queryByText(/available/i)).toBeNull();
});

it('creates a channel without an observed revision', async () => {
  const client = mockClient({
    readChannel: vi.fn(async () => snapshot({ revision: 1n, joined: false, cursor: 0n, posts: [] })),
  });
  render(page({ client }));
  fireEvent.change(screen.getByLabelText('Channel ID'), { target: { value: channelId } });
  fireEvent.click(screen.getByRole('button', { name: 'Create channel' }));
  await waitFor(() =>
    expect(client.createChannel).toHaveBeenCalledWith(
      expect.objectContaining({ project: projectId, teamId, channelId }),
    ),
  );
  expect(vi.mocked(client.createChannel).mock.calls[0][0]).not.toHaveProperty('expectedRevision');
  expect(await screen.findByText('No posts in this channel view.')).toBeVisible();
});

it('joins and leaves with the observed revision', async () => {
  const client = mockClient({
    readChannel: vi
      .fn()
      .mockResolvedValueOnce(snapshot({ joined: false, posts: [] }))
      .mockResolvedValueOnce(snapshot({ joined: true, posts: [] }))
      .mockResolvedValueOnce(snapshot({ joined: false, posts: [] })),
  });
  render(page({ client }));
  fireEvent.change(screen.getByLabelText('Channel ID'), { target: { value: channelId } });
  fireEvent.click(screen.getByRole('button', { name: 'Read channel' }));
  fireEvent.click(await screen.findByRole('button', { name: 'Join' }));
  await waitFor(() =>
    expect(client.joinChannel).toHaveBeenCalledWith(
      expect.objectContaining({ channelId, expectedRevision: 9007199254740993n }),
    ),
  );
  fireEvent.click(await screen.findByRole('button', { name: 'Leave' }));
  await waitFor(() =>
    expect(client.leaveChannel).toHaveBeenCalledWith(
      expect.objectContaining({ channelId, expectedRevision: 9007199254740993n }),
    ),
  );
});

it('archives with the observed revision as an admin action', async () => {
  const client = mockClient({
    readChannel: vi
      .fn()
      .mockResolvedValueOnce(snapshot())
      .mockResolvedValueOnce(snapshot({ archived: true })),
  });
  await openChannel(client);
  fireEvent.click(screen.getByRole('button', { name: 'Archive' }));
  await waitFor(() =>
    expect(client.archiveChannel).toHaveBeenCalledWith(
      expect.objectContaining({ expectedRevision: 9007199254740993n }),
    ),
  );
  expect((await screen.findAllByText('Archived')).length).toBeGreaterThan(0);
});

it('sends text with a stable request id across retries and rejects oversized payloads', async () => {
  const client = mockClient({
    postToChannel: vi
      .fn()
      .mockRejectedValueOnce(new ConnectError('temporary', Code.Unavailable))
      .mockResolvedValueOnce({ revision: 7n, messageId: 'msg-2' }),
    readChannel: vi
      .fn()
      .mockResolvedValueOnce(snapshot())
      .mockResolvedValueOnce(snapshot({ revision: 7n, posts: [] })),
  });
  await openChannel(client);
  fireEvent.change(screen.getByLabelText('Message'), { target: { value: 'Hold the line' } });
  fireEvent.click(screen.getByRole('button', { name: 'Send' }));
  expect(await screen.findByRole('alert')).toHaveTextContent('unavailable');
  fireEvent.click(screen.getByRole('button', { name: 'Send' }));
  await waitFor(() => expect(client.postToChannel).toHaveBeenCalledTimes(2));
  const calls = vi.mocked(client.postToChannel).mock.calls;
  const first = calls[0][0];
  const second = calls[1][0];
  expect(first).toMatchObject({
    text: 'Hold the line',
    expectedRevision: 9007199254740993n,
  });
  expect(first.requestId).toMatch(/^[0-9a-f-]{36}$/);
  expect(second.requestId).toBe(first.requestId);

  fireEvent.change(screen.getByLabelText('Message'), {
    target: { value: 'x'.repeat(MAX_CHANNEL_TEXT_BYTES + 1) },
  });
  expect(screen.getByRole('button', { name: 'Send' })).toBeDisabled();
});

it('marks read through the last displayed post revision', async () => {
  const client = mockClient({
    readChannel: vi
      .fn()
      .mockResolvedValueOnce(snapshot())
      .mockResolvedValueOnce(snapshot({ cursor: 5n, posts: [] })),
  });
  await openChannel(client);
  fireEvent.click(screen.getByRole('button', { name: 'Mark read through 5' }));
  await waitFor(() =>
    expect(client.advanceReaderCursor).toHaveBeenCalledWith(
      expect.objectContaining({
        expectedRevision: 9007199254740993n,
        cursor: 5n,
      }),
    ),
  );
});

it('pages unread posts with afterRevision without advancing the durable cursor', async () => {
  const firstPost = {
    revision: 5n,
    messageId: 'msg-1',
    sender: 'agent:quinn',
    text: 'First page',
    mentions: [],
  };
  const secondPost = {
    revision: 9n,
    messageId: 'msg-2',
    sender: 'agent:remy',
    text: 'Second page',
    mentions: [],
  };
  const client = mockClient({
    readChannel: vi.fn(async (input) => {
      if (input.afterRevision === 5n) {
        return snapshot({ cursor: 2n, revision: 12n, posts: [secondPost] });
      }
      return snapshot({ cursor: 2n, revision: 12n, posts: [firstPost] });
    }),
  });
  await openChannel(client);
  expect(client.readChannel).toHaveBeenCalledWith(expect.objectContaining({ channelId, limit: CHANNEL_READ_LIMIT }));
  expect(vi.mocked(client.readChannel).mock.calls[0][0]).not.toHaveProperty('afterRevision');
  expect(screen.getByText('First page')).toBeVisible();
  expect(screen.queryByRole('button', { name: 'First unread page' })).toBeNull();
  fireEvent.click(screen.getByRole('button', { name: 'Next unread page' }));
  expect(await screen.findByText('Second page')).toBeVisible();
  expect(screen.queryByText('First page')).toBeNull();
  await waitFor(() =>
    expect(client.readChannel).toHaveBeenCalledWith(
      expect.objectContaining({ channelId, afterRevision: 5n, limit: CHANNEL_READ_LIMIT }),
    ),
  );
  expect(client.advanceReaderCursor).not.toHaveBeenCalled();
  fireEvent.click(screen.getByRole('button', { name: 'First unread page' }));
  expect(await screen.findByText('First page')).toBeVisible();
  await waitFor(() => {
    const latest = vi.mocked(client.readChannel).mock.calls.at(-1)?.[0];
    expect(latest).toEqual(expect.objectContaining({ channelId, limit: CHANNEL_READ_LIMIT }));
    expect(latest).not.toHaveProperty('afterRevision');
  });
  fireEvent.click(screen.getByRole('button', { name: 'Next unread page' }));
  expect(await screen.findByText('Second page')).toBeVisible();
  fireEvent.click(screen.getByRole('button', { name: 'Mark read through 9' }));
  await waitFor(() => expect(client.advanceReaderCursor).toHaveBeenCalledWith(expect.objectContaining({ cursor: 9n })));
});

it('lets a reader finish paging when the remaining space only allows one cursor advance', async () => {
  const client = mockClient({
    readChannel: vi.fn(async ({ afterRevision }) =>
      snapshot({
        revision: 4092n,
        cursor: 2n,
        posts: [{ ...snapshot().posts[0], revision: afterRevision ? 4092n : 10n }],
      }),
    ),
    advanceReaderCursor: vi
      .fn()
      .mockRejectedValueOnce(new ConnectError('limit', Code.ResourceExhausted))
      .mockResolvedValueOnce({ revision: 4093n }),
  });
  await openChannel(client);
  fireEvent.click(screen.getByRole('button', { name: 'Mark read through 10' }));
  expect(await screen.findByText(/Read the remaining pages/)).toBeVisible();
  fireEvent.click(screen.getByRole('button', { name: 'Next unread page' }));
  fireEvent.click(await screen.findByRole('button', { name: 'Mark read through 4092' }));
  await waitFor(() =>
    expect(client.advanceReaderCursor).toHaveBeenLastCalledWith(
      expect.objectContaining({ expectedRevision: 4092n, cursor: 4092n }),
    ),
  );
});

it('keeps mark-read on a short page and a final empty continuation page', async () => {
  const shortPage = Array.from(
    { length: 3 },
    (_, index): ChannelPost => ({
      revision: BigInt(10 + index),
      messageId: `msg-short-${index}`,
      sender: 'agent:quinn',
      text: `Short ${index}`,
      mentions: [],
    }),
  );
  const client = mockClient({
    readChannel: vi.fn(async (input) => {
      if (input.afterRevision === 12n) {
        return snapshot({ cursor: 2n, revision: 40n, posts: [] });
      }
      if (input.afterRevision === 5n) {
        return snapshot({ cursor: 2n, revision: 40n, posts: shortPage });
      }
      return snapshot({
        cursor: 2n,
        revision: 40n,
        posts: [{ revision: 5n, messageId: 'msg-1', sender: 'agent:quinn', text: 'Anchor', mentions: [] }],
      });
    }),
  });
  await openChannel(client);
  fireEvent.click(screen.getByRole('button', { name: 'Next unread page' }));
  expect(await screen.findByText('Short 2')).toBeVisible();
  expect(screen.getByRole('button', { name: 'Mark read through 12' })).toBeVisible();
  fireEvent.click(screen.getByRole('button', { name: 'Next unread page' }));
  expect(await screen.findByText('No posts in this channel view.')).toBeVisible();
  expect(screen.getByRole('button', { name: 'Mark read through 12' })).toBeVisible();
  expect(screen.queryByRole('button', { name: 'Next unread page' })).toBeNull();
  fireEvent.click(screen.getByRole('button', { name: 'Mark read through 12' }));
  await waitFor(() =>
    expect(client.advanceReaderCursor).toHaveBeenCalledWith(expect.objectContaining({ cursor: 12n })),
  );
});

it('clears continuation and drafts when access is denied while paging', async () => {
  const client = mockClient({
    readChannel: vi
      .fn()
      .mockResolvedValueOnce(
        snapshot({
          cursor: 2n,
          revision: 20n,
          posts: [{ revision: 5n, messageId: 'msg-1', sender: 'agent:quinn', text: 'Secret page', mentions: [] }],
        }),
      )
      .mockRejectedValueOnce(new ConnectError('denied', Code.PermissionDenied)),
  });
  await openChannel(client);
  fireEvent.change(screen.getByLabelText('Message'), { target: { value: 'Draft' } });
  fireEvent.change(screen.getByLabelText('Mentions'), { target: { value: 'agent:remy' } });
  fireEvent.click(screen.getByRole('button', { name: 'Next unread page' }));
  expect(await screen.findByRole('alert')).toHaveTextContent('do not have access');
  expect(screen.queryByText('Secret page')).toBeNull();
  expect(screen.queryByLabelText('Message')).toBeNull();
  expect(screen.queryByLabelText('Mentions')).toBeNull();
  expect(screen.queryByRole('button', { name: 'Next unread page' })).toBeNull();
  expect(screen.queryByRole('button', { name: 'First unread page' })).toBeNull();
});

it('clears continuation when switching channels', async () => {
  const client = mockClient({
    listChannels: vi.fn(async () => [summary({ channelId: 'releases' }), summary({ channelId: 'ops' })]),
    readChannel: vi.fn(async (input) => {
      if (input.channelId === 'ops') {
        return snapshot({
          posts: [{ revision: 8n, messageId: 'msg-ops', sender: 'agent:remy', text: 'In ops', mentions: [] }],
        });
      }
      if (input.afterRevision === 5n) {
        return snapshot({
          revision: 20n,
          posts: [{ revision: 9n, messageId: 'msg-2', sender: 'agent:quinn', text: 'Continued', mentions: [] }],
        });
      }
      return snapshot({
        revision: 20n,
        posts: [{ revision: 5n, messageId: 'msg-1', sender: 'agent:quinn', text: 'In releases', mentions: [] }],
      });
    }),
  });
  render(page({ client }));
  fireEvent.click(await screen.findByRole('button', { name: 'releases' }));
  expect(await screen.findByText('In releases')).toBeVisible();
  fireEvent.click(screen.getByRole('button', { name: 'Next unread page' }));
  expect(await screen.findByText('Continued')).toBeVisible();
  fireEvent.click(screen.getByRole('button', { name: 'ops' }));
  expect(await screen.findByText('In ops')).toBeVisible();
  expect(screen.queryByText('Continued')).toBeNull();
  expect(screen.queryByRole('button', { name: 'First unread page' })).toBeNull();
  const opsReads = vi.mocked(client.readChannel).mock.calls.filter(([input]) => input.channelId === 'ops');
  expect(opsReads.length).toBeGreaterThan(0);
  expect(opsReads.every(([input]) => input.afterRevision === undefined)).toBe(true);
});

it('clears channel content immediately when authentication fails', async () => {
  const signedOut = vi.fn();
  const client = mockClient({
    readChannel: vi.fn(async () => {
      throw new ConnectError('Sign in again.', Code.Unauthenticated);
    }),
  });
  render(page({ client, onUnauthenticated: signedOut }));
  fireEvent.change(screen.getByLabelText('Channel ID'), { target: { value: channelId } });
  fireEvent.click(screen.getByRole('button', { name: 'Read channel' }));
  await waitFor(() => expect(signedOut).toHaveBeenCalledOnce());
  expect(screen.queryByRole('list', { name: 'Channel posts' })).toBeNull();
  expect(screen.queryByText('Ship the patch')).toBeNull();
});

it('does not replay an offline channel post after leaving the team scope and reconnecting', async () => {
  onlineManager.setOnline(false);
  const client = mockClient({
    listChannels: vi.fn(async () => []),
    readChannel: vi.fn(async (input) =>
      snapshot({
        posts: [
          {
            revision: 5n,
            messageId: `msg-${input.teamId}`,
            sender: 'agent:quinn',
            text: `In ${input.teamId}`,
            mentions: [],
          },
        ],
      }),
    ),
  });
  const queries = new QueryClient();
  const view = render(
    <QueryClientProvider client={queries}>
      <TeamChannelPanel project={projectId} teamId="team-a" tag="current" onUnauthenticated={vi.fn()} client={client} />
    </QueryClientProvider>,
  );
  fireEvent.change(screen.getByLabelText('Channel ID'), { target: { value: channelId } });
  fireEvent.click(screen.getByRole('button', { name: 'Read channel' }));
  expect(await screen.findByText('In team-a')).toBeVisible();
  fireEvent.change(screen.getByLabelText('Message'), { target: { value: 'Hold the line' } });
  fireEvent.click(screen.getByRole('button', { name: 'Send' }));
  expect(await screen.findByRole('alert')).toHaveTextContent('unavailable');
  expect(client.postToChannel).not.toHaveBeenCalled();
  view.rerender(
    <QueryClientProvider client={queries}>
      <TeamChannelPanel project={projectId} teamId="team-b" tag="current" onUnauthenticated={vi.fn()} client={client} />
    </QueryClientProvider>,
  );
  fireEvent.change(screen.getByLabelText('Channel ID'), { target: { value: channelId } });
  fireEvent.click(screen.getByRole('button', { name: 'Read channel' }));
  expect(await screen.findByText('In team-b')).toBeVisible();
  onlineManager.setOnline(true);
  await act(async () => {});
  expect(client.postToChannel).not.toHaveBeenCalled();
});

it('does not leak posts across team selection changes', async () => {
  let release!: (value: ChannelSnapshot) => void;
  const pending = new Promise<ChannelSnapshot>((resolve) => {
    release = resolve;
  });
  const client = mockClient({
    listChannels: vi.fn(async () => []),
    readChannel: vi.fn(async (input) => {
      if (input.teamId === 'team-a') return pending;
      return snapshot({
        posts: [{ revision: 9n, messageId: 'msg-b', sender: 'agent:remy', text: 'Team B only', mentions: [] }],
      });
    }),
  });
  const queries = new QueryClient();
  const view = render(
    <QueryClientProvider client={queries}>
      <TeamChannelPanel project={projectId} teamId="team-a" tag="current" onUnauthenticated={vi.fn()} client={client} />
    </QueryClientProvider>,
  );
  fireEvent.change(screen.getByLabelText('Channel ID'), { target: { value: channelId } });
  fireEvent.click(screen.getByRole('button', { name: 'Read channel' }));
  expect(await screen.findByText('Loading channel…')).toBeVisible();
  view.rerender(
    <QueryClientProvider client={queries}>
      <TeamChannelPanel project={projectId} teamId="team-b" tag="current" onUnauthenticated={vi.fn()} client={client} />
    </QueryClientProvider>,
  );
  fireEvent.change(screen.getByLabelText('Channel ID'), { target: { value: channelId } });
  fireEvent.click(screen.getByRole('button', { name: 'Read channel' }));
  expect(await screen.findByText('Team B only')).toBeVisible();
  await act(async () => {
    release(
      snapshot({
        posts: [{ revision: 3n, messageId: 'msg-a', sender: 'agent:quinn', text: 'Team A stale', mentions: [] }],
      }),
    );
  });
  expect(screen.queryByText('Team A stale')).toBeNull();
  expect(screen.getByText('Team B only')).toBeVisible();
});

it('does not leak discovered channels across team selection changes', async () => {
  let release!: (value: ChannelSummary[]) => void;
  const pending = new Promise<ChannelSummary[]>((resolve) => {
    release = resolve;
  });
  const client = mockClient({
    listChannels: vi.fn(async (input) => {
      if (input.teamId === 'team-a') return pending;
      return [summary({ channelId: 'team-b-only', revision: 4n })];
    }),
    readChannel: vi.fn(async () => snapshot({ posts: [] })),
  });
  const queries = new QueryClient();
  const view = render(
    <QueryClientProvider client={queries}>
      <TeamChannelPanel project={projectId} teamId="team-a" tag="current" onUnauthenticated={vi.fn()} client={client} />
    </QueryClientProvider>,
  );
  expect(await screen.findByText('Loading channels…')).toBeVisible();
  view.rerender(
    <QueryClientProvider client={queries}>
      <TeamChannelPanel project={projectId} teamId="team-b" tag="current" onUnauthenticated={vi.fn()} client={client} />
    </QueryClientProvider>,
  );
  expect(await screen.findByRole('button', { name: 'team-b-only' })).toBeVisible();
  await act(async () => {
    release([summary({ channelId: 'team-a-stale', revision: 2n })]);
  });
  expect(screen.queryByRole('button', { name: 'team-a-stale' })).toBeNull();
  expect(screen.getByRole('button', { name: 'team-b-only' })).toBeVisible();
});

it('clears posts and drafts when selecting another discovered channel', async () => {
  const client = mockClient({
    listChannels: vi.fn(async () => [summary({ channelId: 'releases' }), summary({ channelId: 'ops' })]),
    readChannel: vi.fn(async (input) =>
      snapshot({
        posts: [
          {
            revision: 5n,
            messageId: `msg-${input.channelId}`,
            sender: 'agent:quinn',
            text: `In ${input.channelId}`,
            mentions: [],
          },
        ],
      }),
    ),
  });
  render(page({ client }));
  fireEvent.click(await screen.findByRole('button', { name: 'releases' }));
  expect(await screen.findByText('In releases')).toBeVisible();
  fireEvent.change(screen.getByLabelText('Message'), { target: { value: 'Secret draft' } });
  fireEvent.change(screen.getByLabelText('Mentions'), { target: { value: 'agent:remy' } });
  fireEvent.click(screen.getByRole('button', { name: 'ops' }));
  expect(await screen.findByText('In ops')).toBeVisible();
  expect(screen.queryByText('In releases')).toBeNull();
  expect(screen.getByLabelText('Message')).toHaveValue('');
  expect(screen.getByLabelText('Mentions')).toHaveValue('');
  expect(screen.getByLabelText('Channel ID')).toHaveValue('ops');
});

it('clears channel content when a membership command is denied', async () => {
  const client = mockClient({
    readChannel: vi.fn(async () => snapshot({ joined: false, posts: [] })),
    joinChannel: vi.fn(async () => {
      throw new ConnectError('denied', Code.PermissionDenied);
    }),
  });
  render(page({ client }));
  fireEvent.change(screen.getByLabelText('Channel ID'), { target: { value: channelId } });
  fireEvent.click(screen.getByRole('button', { name: 'Read channel' }));
  fireEvent.click(await screen.findByRole('button', { name: 'Join' }));
  expect(await screen.findByRole('alert')).toHaveTextContent('do not have access');
  expect(screen.queryByRole('button', { name: 'Join' })).toBeNull();
  expect(screen.queryByText(/rev /)).toBeNull();
});

it('reuses the original revision after a lost response and a refresh', async () => {
  const client = mockClient({
    postToChannel: vi
      .fn()
      .mockRejectedValueOnce(new ConnectError('offline', Code.Unavailable))
      .mockResolvedValueOnce({ revision: 6n, messageId: 'm' }),
    readChannel: vi
      .fn()
      .mockResolvedValueOnce(snapshot({ revision: 5n }))
      .mockResolvedValue(snapshot({ revision: 7n })),
  });
  await openChannel(client);
  fireEvent.change(screen.getByLabelText('Message'), { target: { value: 'Approved' } });
  fireEvent.click(screen.getByRole('button', { name: 'Send' }));
  await screen.findByRole('alert');
  fireEvent.click(screen.getByRole('button', { name: 'Refresh channel' }));
  await screen.findByText('rev 7');
  fireEvent.click(screen.getByRole('button', { name: 'Send' }));
  await waitFor(() => expect(client.postToChannel).toHaveBeenCalledTimes(2));
  const calls = vi.mocked(client.postToChannel).mock.calls;
  expect(calls[1][0]).toEqual(calls[0][0]);
});

it('links a public reply to the displayed post without changing its audience', async () => {
  const client = mockClient();
  await openChannel(client);
  fireEvent.click(screen.getByRole('button', { name: 'Reply to agent:quinn' }));
  fireEvent.change(screen.getByLabelText('Message'), { target: { value: 'Ready to test' } });
  fireEvent.click(screen.getByRole('button', { name: 'Send' }));
  await waitFor(() =>
    expect(client.postToChannel).toHaveBeenCalledWith(
      expect.objectContaining({
        channelId,
        replyTo: 'msg-1',
        text: 'Ready to test',
      }),
    ),
  );
  await waitFor(() => expect(screen.queryByRole('button', { name: 'Cancel reply' })).toBeNull());
});

it('sends explicit mentions and preserves them with the original revision across retries', async () => {
  const client = mockClient({
    postToChannel: vi
      .fn()
      .mockRejectedValueOnce(new ConnectError('temporary', Code.Unavailable))
      .mockResolvedValueOnce({ revision: 7n, messageId: 'msg-2' }),
    readChannel: vi
      .fn()
      .mockResolvedValueOnce(snapshot())
      .mockResolvedValue(snapshot({ revision: 7n, posts: [] })),
  });
  await openChannel(client);
  fireEvent.change(screen.getByLabelText('Message'), { target: { value: 'Need a review' } });
  fireEvent.change(screen.getByLabelText('Mentions'), {
    target: { value: 'agent:remy, person:ada' },
  });
  fireEvent.click(screen.getByRole('button', { name: 'Send' }));
  expect(await screen.findByRole('alert')).toHaveTextContent('unavailable');
  fireEvent.click(screen.getByRole('button', { name: 'Refresh channel' }));
  await screen.findByText('rev 7');
  fireEvent.click(screen.getByRole('button', { name: 'Send' }));
  await waitFor(() => expect(client.postToChannel).toHaveBeenCalledTimes(2));
  const calls = vi.mocked(client.postToChannel).mock.calls;
  expect(calls[0][0]).toMatchObject({
    text: 'Need a review',
    expectedRevision: 9007199254740993n,
    mentions: ['agent:remy', 'person:ada'],
  });
  expect(calls[1][0]).toEqual(calls[0][0]);
});

it('resets the stable request when mentions are edited after a failed send', async () => {
  const client = mockClient({
    postToChannel: vi
      .fn()
      .mockRejectedValueOnce(new ConnectError('temporary', Code.Unavailable))
      .mockResolvedValueOnce({ revision: 7n, messageId: 'msg-2' }),
  });
  await openChannel(client);
  fireEvent.change(screen.getByLabelText('Message'), { target: { value: 'Ping remy' } });
  fireEvent.change(screen.getByLabelText('Mentions'), { target: { value: 'agent:remy' } });
  fireEvent.click(screen.getByRole('button', { name: 'Send' }));
  await screen.findByRole('alert');
  fireEvent.change(screen.getByLabelText('Mentions'), {
    target: { value: 'agent:remy, person:ada' },
  });
  fireEvent.click(screen.getByRole('button', { name: 'Send' }));
  await waitFor(() => expect(client.postToChannel).toHaveBeenCalledTimes(2));
  const calls = vi.mocked(client.postToChannel).mock.calls;
  expect(calls[0][0].mentions).toEqual(['agent:remy']);
  expect(calls[1][0].mentions).toEqual(['agent:remy', 'person:ada']);
  expect(calls[1][0].requestId).not.toBe(calls[0][0].requestId);
});

it('rejects oversized or malformed mention drafts before send', async () => {
  const client = mockClient();
  await openChannel(client);
  fireEvent.change(screen.getByLabelText('Message'), { target: { value: 'Hold' } });
  fireEvent.change(screen.getByLabelText('Mentions'), { target: { value: 'agent:' + 'é'.repeat(510) } });
  expect(screen.getByRole('button', { name: 'Send' })).toBeDisabled();
  fireEvent.change(screen.getByLabelText('Mentions'), { target: { value: 'remy' } });
  expect(screen.getByRole('button', { name: 'Send' })).toBeDisabled();
  fireEvent.change(screen.getByLabelText('Mentions'), {
    target: { value: Array.from({ length: 129 }, (_, i) => `agent:a${i}`).join(', ') },
  });
  expect(screen.getByRole('button', { name: 'Send' })).toBeDisabled();
  fireEvent.change(screen.getByLabelText('Mentions'), { target: { value: 'agent:remy' } });
  expect(screen.getByRole('button', { name: 'Send' })).toBeEnabled();
});

it('clears authored mentions when access is denied', async () => {
  const client = mockClient({
    postToChannel: vi.fn(async () => {
      throw new ConnectError('denied', Code.PermissionDenied);
    }),
  });
  await openChannel(client);
  fireEvent.change(screen.getByLabelText('Message'), { target: { value: 'Secret' } });
  fireEvent.change(screen.getByLabelText('Mentions'), { target: { value: 'agent:remy' } });
  fireEvent.click(screen.getByRole('button', { name: 'Send' }));
  expect(await screen.findByRole('alert')).toHaveTextContent('do not have access');
  expect(screen.queryByLabelText('Message')).toBeNull();
  expect(screen.queryByLabelText('Mentions')).toBeNull();
  expect(screen.queryByText('Ship the patch')).toBeNull();
  expect(screen.queryByRole('list', { name: 'Channel posts' })).toBeNull();
});

it('clears authored mentions when switching channels', async () => {
  const client = mockClient({
    readChannel: vi.fn(async (input) =>
      snapshot({
        posts: [
          {
            revision: 5n,
            messageId: `msg-${input.channelId}`,
            sender: 'agent:quinn',
            text: `In ${input.channelId}`,
            mentions: [],
          },
        ],
      }),
    ),
  });
  await openChannel(client);
  fireEvent.change(screen.getByLabelText('Message'), { target: { value: 'Draft' } });
  fireEvent.change(screen.getByLabelText('Mentions'), { target: { value: 'agent:remy' } });
  fireEvent.change(screen.getByLabelText('Channel ID'), { target: { value: 'ops' } });
  fireEvent.click(screen.getByRole('button', { name: 'Read channel' }));
  expect(await screen.findByText('In ops')).toBeVisible();
  expect(screen.getByLabelText('Message')).toHaveValue('');
  expect(screen.getByLabelText('Mentions')).toHaveValue('');
});

it('clears authored mentions when switching teams', async () => {
  const client = mockClient();
  const queries = new QueryClient();
  const view = render(
    <QueryClientProvider client={queries}>
      <TeamChannelPanel project={projectId} teamId="team-a" tag="current" onUnauthenticated={vi.fn()} client={client} />
    </QueryClientProvider>,
  );
  fireEvent.change(screen.getByLabelText('Channel ID'), { target: { value: channelId } });
  fireEvent.click(screen.getByRole('button', { name: 'Read channel' }));
  await screen.findByRole('list', { name: 'Channel posts' });
  fireEvent.change(screen.getByLabelText('Message'), { target: { value: 'Team A draft' } });
  fireEvent.change(screen.getByLabelText('Mentions'), { target: { value: 'person:ada' } });
  view.rerender(
    <QueryClientProvider client={queries}>
      <TeamChannelPanel project={projectId} teamId="team-b" tag="current" onUnauthenticated={vi.fn()} client={client} />
    </QueryClientProvider>,
  );
  fireEvent.change(screen.getByLabelText('Channel ID'), { target: { value: channelId } });
  fireEvent.click(screen.getByRole('button', { name: 'Read channel' }));
  await screen.findByRole('list', { name: 'Channel posts' });
  expect(screen.getByLabelText('Message')).toHaveValue('');
  expect(screen.getByLabelText('Mentions')).toHaveValue('');
});

it('hides prior membership and posts when discovery loses access during refresh', async () => {
  const client = mockClient();
  await openChannel(client);
  expect(await screen.findByRole('button', { name: channelId })).toBeVisible();
  vi.mocked(client.listChannels).mockRejectedValueOnce(new ConnectError('revoked', Code.PermissionDenied));
  fireEvent.click(screen.getByRole('button', { name: 'Refresh channel' }));
  expect(await screen.findByRole('alert')).toHaveTextContent('do not have access');
  expect(screen.queryByRole('list', { name: 'Discovered channels' })).toBeNull();
  expect(screen.queryByText('Ship the patch')).toBeNull();
  expect(screen.queryByLabelText('Message')).toBeNull();
});

it('keeps a named channel readable if only discovery is unavailable', async () => {
  const client = mockClient();
  vi.mocked(client.listChannels).mockRejectedValue(new ConnectError('offline', Code.Unavailable));
  await openChannel(client);
  expect(await screen.findByRole('alert')).toHaveTextContent('Channel discovery is unavailable');
  expect(screen.queryByText('No channels discovered for this team yet.')).toBeNull();
  expect(screen.getByText('Ship the patch')).toBeVisible();
});

it('browses and filters a large directory without opening a channel until selection', async () => {
  const client = mockClient({
    listChannels: vi.fn(async () =>
      Array.from({ length: 129 }, (_, i) => summary({ channelId: 'room-' + String(i).padStart(3, '0') })),
    ),
  });
  render(page({ client }));
  const list = await screen.findByRole('list', { name: 'Discovered channels' });
  expect(within(list).getAllByRole('button')).toHaveLength(12);
  fireEvent.click(screen.getByRole('button', { name: 'Next channels' }));
  expect(within(list).getByRole('button', { name: 'room-012' })).toBeVisible();
  const filter = screen.getByRole('searchbox', { name: 'Filter channels' });
  fireEvent.change(filter, { target: { value: 'missing' } });
  expect(screen.getByText('No matching channels.')).toBeVisible();
  fireEvent.change(filter, { target: { value: 'ROOM-128' } });
  expect(client.readChannel).not.toHaveBeenCalled();
  fireEvent.click(screen.getByRole('button', { name: 'room-128' }));
  await waitFor(() =>
    expect(client.readChannel).toHaveBeenCalledWith(expect.objectContaining({ channelId: 'room-128' })),
  );
});

it('shows unread badges only for known positive counts and offers Unread only when any count is known', async () => {
  const client = mockClient({
    listChannels: vi.fn(async () => [
      summary({ channelId: 'one', unreadPosts: 1 }),
      summary({ channelId: 'many', unreadPosts: 2 }),
      summary({ channelId: 'caught-up', unreadPosts: 0 }),
      summary({ channelId: 'legacy' }),
    ]),
  });
  render(page({ client }));
  const discovered = await screen.findByRole('list', { name: 'Discovered channels' });
  expect(within(discovered).getByLabelText('1 unread post')).toBeVisible();
  expect(within(discovered).getByLabelText('2 unread posts')).toBeVisible();
  expect(within(discovered).queryByLabelText('0 unread posts')).toBeNull();
  expect(within(discovered).queryByLabelText('0 unread post')).toBeNull();
  expect(screen.getByRole('checkbox', { name: 'Unread only' })).toBeVisible();
  expect(client.readChannel).not.toHaveBeenCalled();
});

it('filters Unread only to joined positives including archived without speculative reads', async () => {
  const client = mockClient({
    listChannels: vi.fn(async () => [
      summary({ channelId: 'inbox', joined: true, archived: false, unreadPosts: 2 }),
      summary({ channelId: 'cold', joined: true, archived: true, unreadPosts: 1 }),
      summary({ channelId: 'done', joined: true, archived: false, unreadPosts: 0 }),
      summary({ channelId: 'opaque', joined: true, archived: false }),
      summary({ channelId: 'spectator', joined: false, archived: false }),
    ]),
  });
  render(page({ client }));
  const discovered = await screen.findByRole('list', { name: 'Discovered channels' });
  expect(within(discovered).getByRole('button', { name: 'inbox' })).toBeVisible();
  expect(within(discovered).getByRole('button', { name: 'cold' })).toBeVisible();
  expect(within(discovered).getByRole('button', { name: 'done' })).toBeVisible();
  expect(within(discovered).getByRole('button', { name: 'opaque' })).toBeVisible();
  expect(within(discovered).getByRole('button', { name: 'spectator' })).toBeVisible();
  expect(client.readChannel).not.toHaveBeenCalled();

  fireEvent.click(screen.getByRole('checkbox', { name: 'Unread only' }));
  expect(within(discovered).getByRole('button', { name: 'inbox' })).toBeVisible();
  expect(within(discovered).getByRole('button', { name: 'cold' })).toBeVisible();
  expect(within(discovered).getByLabelText('2 unread posts')).toBeVisible();
  expect(within(discovered).getByLabelText('1 unread post')).toBeVisible();
  expect(within(discovered).queryByRole('button', { name: 'done' })).toBeNull();
  expect(within(discovered).queryByRole('button', { name: 'opaque' })).toBeNull();
  expect(screen.getByText('Channels with unavailable unread counts are hidden.')).toBeVisible();
  expect(within(discovered).queryByRole('button', { name: 'spectator' })).toBeNull();
  expect(client.readChannel).not.toHaveBeenCalled();

  fireEvent.click(within(discovered).getByRole('button', { name: 'cold' }));
  await waitFor(() => expect(client.readChannel).toHaveBeenCalledWith(expect.objectContaining({ channelId: 'cold' })));
  expect(client.readChannel).toHaveBeenCalledTimes(1);
});

it('invalidates discovery after mark read so refresh does not keep a stale unread badge', async () => {
  const client = mockClient({
    listChannels: vi
      .fn()
      .mockResolvedValueOnce([summary({ channelId, joined: true, unreadPosts: 2 })])
      .mockResolvedValue([summary({ channelId, joined: true, unreadPosts: 0 })]),
    readChannel: vi
      .fn()
      .mockResolvedValueOnce(snapshot())
      .mockResolvedValue(snapshot({ cursor: 5n, posts: [] })),
  });
  render(page({ client }));
  const discovered = await screen.findByRole('list', { name: 'Discovered channels' });
  expect(within(discovered).getByLabelText('2 unread posts')).toBeVisible();
  fireEvent.click(within(discovered).getByRole('button', { name: channelId }));
  await screen.findByRole('list', { name: 'Channel posts' });
  fireEvent.click(screen.getByRole('button', { name: 'Mark read through 5' }));
  await waitFor(() => expect(client.advanceReaderCursor).toHaveBeenCalled());
  await waitFor(() => expect(client.listChannels).toHaveBeenCalledTimes(2));
  await waitFor(() => expect(screen.queryByLabelText('2 unread posts')).toBeNull());
  expect(screen.queryByLabelText(/unread post/)).toBeNull();
  fireEvent.click(screen.getByRole('button', { name: 'Refresh channel' }));
  await waitFor(() => expect(client.listChannels).toHaveBeenCalledTimes(3));
  expect(screen.queryByLabelText(/unread post/)).toBeNull();
  expect(await screen.findByRole('checkbox', { name: 'Unread only' })).toBeVisible();
});

it('keeps discovery usable when an older host omits unread counts', async () => {
  const client = mockClient({
    listChannels: vi.fn(async () => [
      summary({ channelId: 'releases', joined: true, archived: false }),
      summary({ channelId: 'ops', joined: false, archived: true }),
    ]),
  });
  render(page({ client }));
  const discovered = await screen.findByRole('list', { name: 'Discovered channels' });
  expect(screen.queryByRole('checkbox', { name: 'Unread only' })).toBeNull();
  expect(within(discovered).queryByLabelText(/unread post/)).toBeNull();
  expect(within(discovered).getByRole('button', { name: 'releases' })).toBeVisible();
  expect(within(discovered).getByRole('button', { name: 'ops' })).toBeVisible();
  expect(client.readChannel).not.toHaveBeenCalled();
  fireEvent.click(within(discovered).getByRole('button', { name: 'releases' }));
  await waitFor(() =>
    expect(client.readChannel).toHaveBeenCalledWith(expect.objectContaining({ channelId: 'releases' })),
  );
});

it('drops the unread count after leave even while the new directory is pending', async () => {
  const client = mockClient({
    listChannels: vi
      .fn()
      .mockResolvedValueOnce([summary({ revision: 5n, unreadPosts: 1 })])
      .mockImplementation(() => new Promise(() => {})),
    readChannel: vi
      .fn()
      .mockResolvedValueOnce(snapshot({ revision: 5n }))
      .mockResolvedValue(snapshot({ revision: 6n, joined: false, cursor: 0n, posts: [] })),
    leaveChannel: vi.fn(async () => ({ revision: 6n })),
  });
  await openChannel(client);
  expect(await screen.findByLabelText('1 unread post')).toBeVisible();
  fireEvent.click(screen.getByRole('button', { name: 'Leave' }));
  expect(await screen.findByRole('button', { name: 'Join' })).toBeVisible();
  expect(client.listChannels).toHaveBeenCalledTimes(2);
  expect(screen.queryByLabelText('1 unread post')).toBeNull();
});
