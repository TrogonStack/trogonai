import { create } from '@bufbuild/protobuf';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { board } from '@trogonai/proto';
import { afterEach, expect, it, vi } from 'vitest';

import type { BoardClient } from '../client';
import { BoardClientProvider } from '../context';
import { TerminalPanel } from './terminal-panel';

afterEach(() => vi.unstubAllGlobals());

it('opens the socket naming the session this tab shows', async () => {
  const thread = create(board.ThreadSchema, {
    threadId: 't-1',
    task: {
      state: 'claimed',
      session: 'sess-1',
      lease: { epoch: 3n, expiresAtMs: BigInt(Date.now() + 600_000) },
      liveRun: { liveness: 'running', terminal: 'sandbox-terminal:lease-1:term-1' },
    },
  });
  const opened: string[] = [];
  vi.stubGlobal(
    'WebSocket',
    class {
      static OPEN = 1;
      constructor(url: string) {
        opened.push(url);
      }
      close() {}
    },
  );
  vi.stubGlobal(
    'fetch',
    vi.fn(async () => new Response(JSON.stringify({ state: 'ready', credentials: 'session', terminal: true }))),
  );
  render(
    <QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}>
      <BoardClientProvider client={{ getThread: async () => thread } as unknown as BoardClient} sessionTag="tag_1">
        <TerminalPanel boardId="b" thread={thread} />
      </BoardClientProvider>
    </QueryClientProvider>,
  );
  await userEvent.click(await screen.findByRole('button', { name: 'View terminal' }));
  await waitFor(() => expect(opened).toHaveLength(1));
  const url = new URL(opened[0]);
  expect(url.pathname + url.search).toBe('/v1/ws?session=tag_1');
});
