import { create } from '@bufbuild/protobuf';
import { fireEvent, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { board } from '@trogonai/proto';
import { describe, expect, it, vi } from 'vitest';

import { IssuesBoard } from './board-view';
import {
  defId,
  optId,
  definitions,
  issue,
  renderWithClient,
  repositoryBoard,
  workflow,
  type FakeClient,
} from './test-support';

function client(overrides: FakeClient = {}, issues = [issue(1n, 'Fix login'), issue(2n, 'Write docs')]): FakeClient {
  return {
    getBoardWorkflow: vi.fn(async () => workflow()),
    listIssueViews: vi.fn(async () => create(board.IssueViewsSchema, {})),
    getRepositoryBoard: vi.fn(async () => repositoryBoard(issues)),
    searchIssues: vi.fn(async () => create(board.IssuePageSchema, { issues })),
    listTenantIssueDefinitions: vi.fn(async () => create(board.TenantIssueDefinitionsSchema, {})),
    listIssueMetadata: vi.fn(async () => create(board.IssueMetadataListSchema, {})),
    ...overrides,
  };
}

const open = vi.fn();
const click = async (name: string) => userEvent.click(await screen.findByRole('button', { name }));

function drag(card: HTMLElement, column: HTMLElement) {
  const dataTransfer = { setData: vi.fn(), getData: vi.fn(), dropEffect: 'move', effectAllowed: 'move' };
  fireEvent.dragStart(card, { dataTransfer });
  fireEvent.dragOver(column, { dataTransfer });
  fireEvent.drop(column, { dataTransfer });
  fireEvent.dragEnd(card, { dataTransfer });
}

describe('dragging cards', () => {
  it('moves a card to the step it is dropped on and ignores drops on its own step', async () => {
    const updateIssue = vi.fn(async (_request: board.UpdateIssueRequest) => issue(1n, 'Fix login'));
    renderWithClient(<IssuesBoard boardId="brd" onOpenIssue={open} />, client({ updateIssue }));
    const card = (await screen.findByText('Fix login')).closest('article')!;
    drag(card, screen.getByRole('region', { name: 'Todo' }));
    expect(updateIssue).not.toHaveBeenCalled();
    drag(card, screen.getByRole('region', { name: 'In review' }));
    await waitFor(() => expect(updateIssue).toHaveBeenCalledTimes(1));
    expect(updateIssue.mock.calls[0]![0]).toMatchObject({ issueId: 'iss-1', patch: { workflowStepId: 's-review' } });
  });

  it('rejects drops outside the swimlane', async () => {
    const updateIssue = vi.fn(async (_request: board.UpdateIssueRequest) => issue(1n, 'Fix login'));
    renderWithClient(
      <IssuesBoard boardId="brd" onOpenIssue={open} />,
      client({ updateIssue }, [
        issue(1n, 'Fix login', { milestone: 'Winter' }),
        issue(2n, 'Write docs', { milestone: 'Spring' }),
      ]),
    );
    await screen.findByText('Fix login');
    await click('View options');
    await userEvent.selectOptions(screen.getByLabelText('Swimlanes'), 'Milestone');
    await click('Done');
    const winter = within(await screen.findByRole('group', { name: 'Winter' }));
    const spring = within(screen.getByRole('group', { name: 'Spring' }));
    const card = winter.getByText('Fix login').closest('article')!;
    const foreign = spring.getByRole('region', { name: 'In progress' });
    const dataTransfer = { setData: vi.fn(), getData: vi.fn() };
    fireEvent.dragStart(card, { dataTransfer });
    // The browser only accepts a drop where dragover was cancelled.
    expect(fireEvent.dragOver(foreign, { dataTransfer })).toBe(true);
    fireEvent.drop(foreign, { dataTransfer });
    fireEvent.dragEnd(card, { dataTransfer });
    expect(updateIssue).not.toHaveBeenCalled();
    drag(card, winter.getByRole('region', { name: 'In progress' }));
    await waitFor(() => expect(updateIssue).toHaveBeenCalledTimes(1));
    expect(updateIssue.mock.calls[0]![0]).toMatchObject({ issueId: 'iss-1', patch: { workflowStepId: 's-progress' } });
  });
});

describe('issue totals', () => {
  it('counts an issue in two lanes once and leaves hidden steps out of the total', async () => {
    const shared = issue(1n, 'Release', {
      tenantFields: {
        [defId.platforms]: { value: { case: 'multiSelect', value: { values: [optId.mac, optId.linux] } } },
      },
    });
    renderWithClient(
      <IssuesBoard boardId="brd" onOpenIssue={open} />,
      client({ listTenantIssueDefinitions: async () => definitions() }, [
        shared,
        issue(2n, 'Docs', { workflowStepId: 's-progress' }),
        issue(3n, 'Shipped', { workflowStepId: 's-done', status: board.IssueStatus.DONE }),
      ]),
    );
    await screen.findByText('Release');
    expect(screen.getByRole('status', { name: 'Issue count' })).toHaveTextContent('3 issues');
    await click('View options');
    await userEvent.selectOptions(screen.getByLabelText('Swimlanes'), 'Platforms (shared)');
    await userEvent.click(screen.getByLabelText('Done', { selector: 'input' }));
    await click('Done');
    expect(screen.getByRole('status', { name: 'Issue count' })).toHaveTextContent('2 issues');
    const linux = within(screen.getByRole('group', { name: 'Linux' }));
    expect(within(linux.getByRole('region', { name: 'Todo' })).getByRole('heading')).toHaveTextContent(/^Todo1$/);
    expect(within(linux.getByRole('region', { name: 'In progress' })).getByRole('heading')).toHaveTextContent(
      /^In progress0$/,
    );
    const none = within(screen.getByRole('group', { name: 'No selection' }));
    expect(within(none.getByRole('region', { name: 'In progress' })).getByRole('heading')).toHaveTextContent(
      /^In progress1$/,
    );
    expect(screen.queryByRole('region', { name: 'Done' })).not.toBeInTheDocument();
  });

  it('counts the column total from the server without swimlanes', async () => {
    const page = repositoryBoard([issue(1n, 'Fix login')]);
    page.workflowColumns[1]!.total = 40n;
    renderWithClient(
      <IssuesBoard boardId="brd" onOpenIssue={open} />,
      client({ getRepositoryBoard: vi.fn(async () => page) }),
    );
    await screen.findByText('Fix login');
    expect(within(screen.getByRole('region', { name: 'Todo' })).getByRole('heading')).toHaveTextContent(/^Todo40$/);
    expect(screen.getByRole('status', { name: 'Issue count' })).toHaveTextContent('40 issues');
  });

  it('reports a unique list count and says when more pages remain', async () => {
    const searchIssues = vi.fn(async ({ pageToken }: board.SearchIssuesRequest) =>
      pageToken ? { issues: [issue(2n, 'Second')] } : { issues: [issue(1n, 'First')], nextPageToken: 'next' },
    );
    renderWithClient(<IssuesBoard boardId="brd" onOpenIssue={open} />, client({ searchIssues }));
    await screen.findByText('Fix login');
    await userEvent.selectOptions(screen.getByLabelText('Layout'), 'List');
    await screen.findByText('First');
    expect(screen.getByRole('status', { name: 'Issue count' })).toHaveTextContent(/^1 issue loaded$/);
    await click('Load more issues');
    await screen.findByText('Second');
    expect(screen.getByRole('status', { name: 'Issue count' })).toHaveTextContent(/^2 issues$/);
  });
});

describe('list rows', () => {
  it('shows status and fields on list rows', async () => {
    const updateIssue = vi.fn(async (_request: board.UpdateIssueRequest) => issue(1n, 'Fix login'));
    const row = issue(1n, 'Fix login', { assignees: ['ada', 'bea'], milestone: 'Winter', issueType: 'Defect' });
    renderWithClient(<IssuesBoard boardId="brd" onOpenIssue={open} />, client({ updateIssue }, [row]));
    await screen.findByText('Fix login');
    await userEvent.selectOptions(screen.getByLabelText('Layout'), 'List');
    await click('View options');
    for (const name of ['Assignees', 'Milestone', 'Issue type'])
      await userEvent.click(screen.getByLabelText(name, { selector: 'input' }));
    await click('Done');
    const item = within(screen.getByText('Fix login').closest('li')!);
    for (const value of ['ada, bea', 'Winter', 'Defect']) expect(item.getByText(value)).toBeVisible();
    await userEvent.selectOptions(item.getByLabelText('Status for #1'), 'In review');
    await waitFor(() => expect(updateIssue).toHaveBeenCalled());
    expect(updateIssue.mock.calls[0]![0]).toMatchObject({ issueId: 'iss-1', patch: { workflowStepId: 's-review' } });
  });

  it('asks for the canonical issue before a list row becomes a duplicate', async () => {
    const closeIssue = vi.fn(async () => issue(1n, 'Fix login'));
    renderWithClient(<IssuesBoard boardId="brd" onOpenIssue={open} />, client({ closeIssue }));
    await screen.findByText('Fix login');
    await userEvent.selectOptions(screen.getByLabelText('Layout'), 'List');
    await userEvent.selectOptions(await screen.findByLabelText('Status for #1'), 'Duplicate');
    expect(await screen.findByLabelText('Canonical issue')).toBeVisible();
    expect(closeIssue).not.toHaveBeenCalled();
  });
});
