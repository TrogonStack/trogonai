import { create } from '@bufbuild/protobuf';
import { screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { board } from '@trogonai/proto';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { renderApp } from '@/test/render-app';

import type { BoardClient } from '../client';

const fake = vi.hoisted(() => ({ client: {} as Partial<BoardClient> }));

vi.mock('../client', () => ({ createBoardClient: () => fake.client }));

beforeEach(() => {
  vi.stubGlobal(
    'fetch',
    vi.fn(async () => new Response(JSON.stringify({ state: 'ready', credentials: 'server' }))),
  );
});
afterEach(() => vi.unstubAllGlobals());

const readInbox = async () =>
  create(board.ReadInboxResponseSchema, {
    unreadCount: 2n,
    items: [
      { issueId: 'iss-1', issueNumber: 1n, title: 'An issue', commentId: 'c-1', reasons: [] },
      { issueId: 'thr-2', issueNumber: 0n, threadId: 'thr-2', title: 'A task', commentId: 'm-2', reasons: [] },
    ],
  });

describe('inbox route', () => {
  it('routes issue attention to the issue and task attention to the channel inspector', async () => {
    fake.client = { readInbox } as unknown as Partial<BoardClient>;
    const { router } = renderApp('/boards/brd-1/inbox');
    await userEvent.click(await screen.findByRole('button', { name: 'Open An issue' }));
    expect(router.state.location.pathname).toBe('/boards/brd-1/issues/iss-1');
    expect(router.state.location.search).toMatchObject({ comment: 'c-1' });
  });

  it('opens a task in the channel inspector with its message', async () => {
    fake.client = { readInbox } as unknown as Partial<BoardClient>;
    const { router } = renderApp('/boards/brd-1/inbox');
    await userEvent.click(await screen.findByRole('button', { name: 'Open A task' }));
    expect(router.history.location.pathname + router.history.location.search).toBe(
      '/boards/brd-1/channels?view=tasks&thread=thr-2&message=m-2',
    );
  });
});
