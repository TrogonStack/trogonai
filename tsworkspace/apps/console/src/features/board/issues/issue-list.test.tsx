import { create } from '@bufbuild/protobuf';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { board } from '@trogonai/proto';
import { describe, expect, it, vi } from 'vitest';

import type { BoardClient } from '../client';
import { BoardClientProvider } from '../context';
import { IssueList } from './issue-list';

function renderList(listIssues: BoardClient['listIssues']) {
  const client = { listIssues } as BoardClient;
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  return render(
    <QueryClientProvider client={queryClient}>
      <BoardClientProvider client={client}>
        <IssueList boardId="brd-1" />
      </BoardClientProvider>
    </QueryClientProvider>,
  );
}

const issue = (number: bigint, title: string) =>
  create(board.IssueSchema, { id: `iss-${number}`, number, title, status: board.IssueStatus.TODO, labels: ['bug'] });

describe('IssueList', () => {
  it('lists the issues of the board and filters by title', async () => {
    const listIssues = vi.fn(async (_request: unknown) =>
      create(board.IssuePageSchema, { issues: [issue(1n, 'Fix login'), issue(2n, 'Write docs')] }),
    );
    renderList(listIssues as unknown as BoardClient['listIssues']);
    expect(await screen.findByText('Fix login')).toBeInTheDocument();
    expect(screen.getByText('Write docs')).toBeInTheDocument();
    expect(listIssues.mock.calls[0]![0]).toMatchObject({ boardId: 'brd-1' });
    await userEvent.type(screen.getByLabelText('Search issues'), 'docs');
    expect(screen.queryByText('Fix login')).not.toBeInTheDocument();
    expect(screen.getByText('1 of 2 issues')).toBeInTheDocument();
  });

  it('shows an empty state', async () => {
    renderList((async () => create(board.IssuePageSchema, {})) as unknown as BoardClient['listIssues']);
    expect(await screen.findByText('No issues yet')).toBeInTheDocument();
  });

  it('shows the failure', async () => {
    renderList((async () => {
      throw new Error('boom');
    }) as unknown as BoardClient['listIssues']);
    expect(await screen.findByRole('alert')).toHaveTextContent('boom');
  });
});
