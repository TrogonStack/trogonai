import { create } from '@bufbuild/protobuf';
import { screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { board } from '@trogonai/proto';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';

import { isBoardPath } from '@/lib/dashboard-path';
import { renderApp } from '@/test/render-app';

import { fakeClient, message, thread } from '../channels/test-support';

const fake = vi.hoisted(() => ({ client: {} as unknown }));

vi.mock('../client', () => ({ createBoardClient: () => fake.client }));

beforeEach(() => {
  vi.stubGlobal(
    'fetch',
    vi.fn(async () => new Response(JSON.stringify({ state: 'ready', credentials: 'server' }))),
  );
});
afterEach(() => vi.unstubAllGlobals());

it('opens the thread of a task in Channels', async () => {
  const root = message('thr-1', 'Restart the metrics collector');
  const getThread = vi.fn(async () => thread('thr-1', [root]));
  fake.client = fakeClient({
    getThread,
    getRepositoryBoard: async () => create(board.RepositoryBoardSchema, {}),
    getBoardAgents: async () =>
      create(board.BoardAgentsSchema, {
        asOfMs: 1000n,
        working: { tasks: [{ threadId: 'thr-1', channel: 'general', root, stateChangedAtMs: 1n }], total: 1n },
      }),
  });
  const { router } = renderApp('/boards/brd-1/agents');
  await userEvent.click(await screen.findByRole('link', { name: 'Restart the metrics collector' }));
  await waitFor(() => expect(router.state.location.pathname).toBe('/boards/brd-1/channels'));
  await waitFor(() =>
    expect(getThread).toHaveBeenCalledWith(expect.objectContaining({ threadId: 'thr-1' }), expect.anything()),
  );
});

// The deployed Console serves the page, and returns to it after sign-in, only for a path on this list.
it('is a path the Console server serves', () => {
  expect(isBoardPath('/boards/brd-1/agents')).toBe(true);
});
