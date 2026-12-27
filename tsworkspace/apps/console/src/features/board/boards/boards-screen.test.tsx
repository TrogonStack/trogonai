import { create } from '@bufbuild/protobuf';
import { screen, waitFor, within } from '@testing-library/react';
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

describe('boards index', () => {
  it('lists boards and opens one', async () => {
    fake.client = {
      listBoards: async () => create(board.ListBoardsResponseSchema, { boards: [{ id: 'brd-1', name: 'Dev board' }] }),
    } as unknown as Partial<BoardClient>;
    const { router } = renderApp('/boards');
    await userEvent.click(await screen.findByRole('button', { name: /Dev board/ }));
    expect(router.state.location.pathname).toBe('/boards/brd-1/issues');
  });

  it('opens a board by id', async () => {
    fake.client = {
      listBoards: async () => create(board.ListBoardsResponseSchema, {}),
    } as unknown as Partial<BoardClient>;
    const { router } = renderApp('/boards');
    await screen.findByText('No boards yet.');
    await userEvent.type(screen.getByLabelText('Board id'), 'brd-9');
    await userEvent.click(screen.getByRole('button', { name: 'Open board' }));
    expect(router.state.location.pathname).toBe('/boards/brd-9/issues');
  });

  it('opens My issues before choosing a board, loads every readable issue and reloads on reset', async () => {
    const discoverIssues = vi.fn(async () =>
      create(board.DiscoveredIssuePageSchema, {
        issues: [
          {
            boardId: 'ops',
            boardName: 'Operations',
            issue: { id: 'iss-1', number: 1n, title: 'Trace the retry' },
          },
        ],
      }),
    );
    fake.client = {
      listBoards: async () => create(board.ListBoardsResponseSchema, {}),
      listIssueViews: async () => create(board.IssueViewsSchema, {}),
      discoverIssues,
    } as unknown as Partial<BoardClient>;
    const { router } = renderApp('/boards');
    await userEvent.click(await screen.findByRole('button', { name: 'Open my issues' }));
    const dialog = await screen.findByRole('dialog', { name: 'My issues' });
    const result = await within(dialog).findByRole('button', { name: /Operations #1 · Trace the retry/ });
    expect(discoverIssues).toHaveBeenCalledWith(
      expect.objectContaining({ query: '', inbox: board.IssueInboxScope.ALL }),
      expect.anything(),
    );
    // The search is already everything, so only the reset itself can load the results again.
    await waitFor(() => expect(discoverIssues).toHaveBeenCalledTimes(1));
    discoverIssues.mockClear();
    await userEvent.click(within(dialog).getByRole('button', { name: 'New view' }));
    await waitFor(() =>
      expect(discoverIssues).toHaveBeenCalledWith(
        expect.objectContaining({ query: '', inbox: board.IssueInboxScope.ALL }),
        expect.anything(),
      ),
    );
    await userEvent.click(result);
    await waitFor(() => expect(router.state.location.pathname).toBe('/boards/ops/issues/iss-1'));
  });

  it('shows the slice navigation on a board', async () => {
    fake.client = {
      getBoardWorkflow: async () => create(board.BoardWorkflowSchema, {}),
      listIssueViews: async () => create(board.IssueViewsSchema, {}),
      getRepositoryBoard: async () => create(board.RepositoryBoardSchema, {}),
      searchIssues: async () => create(board.IssuePageSchema, {}),
      listTenantIssueDefinitions: async () => create(board.TenantIssueDefinitionsSchema, {}),
      listIssueMetadata: async () => create(board.IssueMetadataListSchema, {}),
    } as unknown as Partial<BoardClient>;
    renderApp('/boards/brd-1/issues');
    expect(await screen.findByRole('heading', { name: 'Issues' })).toBeInTheDocument();
    for (const name of [
      'Issues',
      'Agents',
      'Inbox',
      'Triage',
      'Projects',
      'Insights',
      'Workflow',
      'Automation',
      'Artifacts',
      'Channels',
    ]) {
      expect(screen.getByRole('link', { name })).toBeInTheDocument();
    }
  });
});
