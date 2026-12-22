import { create } from '@bufbuild/protobuf';
import { screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { board } from '@trogonai/proto';
import { describe, expect, it, vi } from 'vitest';

import { IssuesBoard } from './board-view';
import {
  defId,
  definitions,
  issue,
  renderWithClient,
  repositoryBoard,
  workflow,
  type FakeClient,
} from './test-support';

function client(overrides: FakeClient = {}): FakeClient {
  const issues = [issue(1n, 'Fix login'), issue(2n, 'Write docs')];
  return {
    getBoardWorkflow: vi.fn(async () => workflow()),
    listIssueViews: vi.fn(async () => create(board.IssueViewsSchema, {})),
    getRepositoryBoard: vi.fn(async () => repositoryBoard(issues)),
    searchIssues: vi.fn(async () => create(board.IssuePageSchema, { issues })),
    listTenantIssueDefinitions: vi.fn(async () => definitions()),
    listIssueMetadata: vi.fn(async () => create(board.IssueMetadataListSchema, {})),
    ...overrides,
  };
}

const open = vi.fn();

describe('bulk selection', () => {
  it('clears the selection without changing any issue', async () => {
    const updateIssue = vi.fn();
    renderWithClient(<IssuesBoard boardId="brd" onOpenIssue={open} />, client({ updateIssue }));
    await userEvent.click(await screen.findByLabelText('Select #1'));
    await userEvent.click(screen.getByLabelText('Select #2'));
    expect(screen.getByText('2 selected')).toBeVisible();
    await userEvent.click(screen.getByRole('button', { name: 'Clear selection' }));
    expect(screen.getByLabelText('Select #1')).not.toBeChecked();
    expect(screen.getByLabelText('Select #2')).not.toBeChecked();
    expect(screen.queryByRole('region', { name: 'Bulk actions' })).not.toBeInTheDocument();
    expect(updateIssue).not.toHaveBeenCalled();
  });

  it.each([
    ['addLabel', 'Enter a label.'],
    ['removeLabel', 'Enter a label.'],
    ['addAssignee', 'Enter an assignee.'],
    ['removeAssignee', 'Enter an assignee.'],
    ['milestone', 'Enter a milestone.'],
  ])('rejects a blank %s value before sending anything', async (kind, message) => {
    const updateIssue = vi.fn();
    const assignIssue = vi.fn();
    renderWithClient(<IssuesBoard boardId="brd" onOpenIssue={open} />, client({ updateIssue, assignIssue }));
    await userEvent.click(await screen.findByLabelText('Select #1'));
    await userEvent.selectOptions(screen.getByLabelText('Bulk action'), kind);
    await userEvent.type(screen.getByLabelText('Bulk value'), '   ');
    await userEvent.click(screen.getByRole('button', { name: 'Apply to selected' }));
    expect(await screen.findByRole('alert')).toHaveTextContent(message);
    expect(updateIssue).not.toHaveBeenCalled();
    expect(assignIssue).not.toHaveBeenCalled();
    expect(screen.getByLabelText('Select #1')).toBeChecked();
  });

  it('rejects a shared field change that picks no type or field', async () => {
    const updateIssue = vi.fn();
    renderWithClient(<IssuesBoard boardId="brd" onOpenIssue={open} />, client({ updateIssue }));
    await userEvent.click(await screen.findByLabelText('Select #1'));
    await userEvent.selectOptions(screen.getByLabelText('Bulk action'), 'sharedFields');
    await screen.findByLabelText('Apply Platforms');
    await userEvent.click(screen.getByRole('button', { name: 'Apply to selected' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('Choose a shared type or field to apply.');
    expect(updateIssue).not.toHaveBeenCalled();
    await userEvent.click(screen.getByLabelText('Apply Platforms'));
    expect(screen.queryByRole('alert')).not.toBeInTheDocument();
    await userEvent.click(screen.getByRole('button', { name: 'Apply to selected' }));
    expect(await screen.findByText('1 of 1 issues updated.')).toBeVisible();
    expect(updateIssue.mock.calls[0]![0].patch).toMatchObject({ clearTenantFields: [defId.platforms] });
  });
});
