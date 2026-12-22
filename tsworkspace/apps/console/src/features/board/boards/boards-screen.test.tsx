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
