import { create } from '@bufbuild/protobuf';
import { screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { board } from '@trogonai/proto';
import { expect, it, vi } from 'vitest';

import { IssuesBoard } from './board-view';
import { IssueDetail } from './issue-detail';
import { issue, renderWithClient, repositoryBoard, workflow, type FakeClient } from './test-support';

const client = (overrides: FakeClient = {}): FakeClient => ({
  getIssue: vi.fn(async () => issue(7n, 'Seven')),
  getBoardWorkflow: vi.fn(async () => workflow()),
  getIssueRelationships: vi.fn(async () => create(board.IssueRelationshipsSchema, {})),
  getThread: vi.fn(async () => create(board.ThreadSchema, {})),
  explainAccess: vi.fn(async () => create(board.AccessDecisionSchema, { permissions: [board.Permission.MANAGE] })),
  listIssueSuggestions: vi.fn(async () => create(board.IssueSuggestionPageSchema, {})),
  listTenantIssueDefinitions: vi.fn(async () => create(board.TenantIssueDefinitionsSchema, {})),
  listIssueMetadata: vi.fn(async () => create(board.IssueMetadataListSchema, {})),
  listIssueViews: vi.fn(async () => create(board.IssueViewsSchema, {})),
  getRepositoryBoard: vi.fn(async () => repositoryBoard([issue(1n, 'Fix login')])),
  ...overrides,
});

it('leaves a deleted issue with its number for the board to announce', async () => {
  const onDeleted = vi.fn();
  const deleteIssue = vi.fn(async () => create(board.IssueDeletionSchema, {}));
  renderWithClient(
    <IssueDetail boardId="brd" issueId="iss-7" onOpenIssue={vi.fn()} onBack={vi.fn()} onDeleted={onDeleted} />,
    client({ deleteIssue }),
  );
  await userEvent.click(await screen.findByRole('button', { name: 'Delete issue' }));
  await userEvent.click(await screen.findByRole('button', { name: 'Confirm deletion' }));
  await waitFor(() => expect(onDeleted).toHaveBeenCalledWith(7n));
});

it('announces the deleted issue number and focuses New issue', async () => {
  renderWithClient(<IssuesBoard boardId="brd" onOpenIssue={vi.fn()} deleted="7" />, client());
  expect(screen.getByText('Deleted issue #7.')).toHaveAttribute('role', 'status');
  expect(screen.getByRole('button', { name: 'New issue' })).toHaveFocus();
});
