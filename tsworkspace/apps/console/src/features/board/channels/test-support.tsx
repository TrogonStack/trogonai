import { create, type MessageInitShape } from '@bufbuild/protobuf';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { render } from '@testing-library/react';
import { board } from '@trogonai/proto';
import { useState, type ReactNode } from 'react';
import { vi, type Mock } from 'vitest';

import type { BoardClient } from '../client';
import { BoardClientProvider } from '../context';
import { ChannelInspector } from './channel-inspector';
import type { ChannelsSearch } from './search';

export const boardId = 'brd-1';
export const viewer = 'alice';

export const message = (id: string, markdown: string, extra: MessageInitShape<typeof board.MessageSchema> = {}) =>
  create(board.MessageSchema, {
    id,
    author: 'alice',
    revision: 1n,
    content: { markdown },
    canEdit: true,
    canLabel: true,
    ...(extra as object),
  });

export const thread = (
  threadId: string,
  messages: board.Message[],
  extra: MessageInitShape<typeof board.ThreadSchema> = {},
) => create(board.ThreadSchema, { threadId, channel: 'general', messages, ...(extra as object) });

export const boardInfo = (extra: MessageInitShape<typeof board.BoardSchema> = {}) =>
  create(board.BoardSchema, {
    id: boardId,
    name: 'Ops board',
    channels: ['general', 'random'],
    viewerActor: viewer,
    channelActivity: { general: 5n, random: 1n },
    ...(extra as object),
  });

export type FakeClient = { [K in keyof BoardClient]: Mock<(...args: any[]) => any> };

type Methods = Partial<Record<keyof BoardClient, unknown>>;

// A tail that stays open until the test unmounts.
export async function* idleTail(_request: unknown, options?: { signal?: AbortSignal }) {
  await new Promise((_resolve, reject) =>
    options?.signal?.addEventListener('abort', () => reject(new Error('closed'))),
  );
  yield create(board.EventSchema, {});
}

export function fakeClient(methods: Methods = {}) {
  const client = {
    getBoard: vi.fn(async () => boardInfo()),
    listThreads: vi.fn(async () => create(board.ListThreadsResponseSchema, {})),
    listSchedules: vi.fn(async () => create(board.ListSchedulesResponseSchema, {})),
    listTasks: vi.fn(async () => create(board.ListTasksResponseSchema, {})),
    readEvents: vi.fn(async () => create(board.ReadEventsResponseSchema, {})),
    getThread: vi.fn(async () => thread('t-1', [message('m-1', 'hello')])),
    tail: vi.fn(idleTail),
    ...methods,
  };
  return client as unknown as FakeClient;
}

export function Providers({ client, children }: { client: BoardClient | FakeClient; children: ReactNode }) {
  const [queryClient] = useState(() => new QueryClient({ defaultOptions: { queries: { retry: false } } }));
  return (
    <QueryClientProvider client={queryClient}>
      <BoardClientProvider client={client as BoardClient}>{children}</BoardClientProvider>
    </QueryClientProvider>
  );
}

export function Harness({
  initial = {},
  onChange,
}: {
  initial?: ChannelsSearch;
  onChange?: (s: ChannelsSearch) => void;
}) {
  const [search, setSearch] = useState(initial);
  return (
    <ChannelInspector
      boardId={boardId}
      search={search}
      onSearch={(next) => {
        setSearch(next);
        onChange?.(next);
      }}
    />
  );
}

export function renderInspector(client: BoardClient | FakeClient, initial: ChannelsSearch = {}) {
  const changes: ChannelsSearch[] = [];
  const view = render(
    <Providers client={client}>
      <Harness initial={initial} onChange={(next) => changes.push(next)} />
    </Providers>,
  );
  return { ...view, changes };
}
