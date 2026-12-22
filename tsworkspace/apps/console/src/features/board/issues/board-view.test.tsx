import { create } from '@bufbuild/protobuf';
import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { board } from '@trogonai/proto';
import { describe, expect, it, vi } from 'vitest';

import { IssuesBoard } from './board-view';
import { issue, renderWithClient, repositoryBoard, workflow, type FakeClient } from './test-support';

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

describe('IssuesBoard', () => {
  it('shows the workflow steps as columns and sends the step id on a status change', async () => {
    const updateIssue = vi.fn(async () => issue(1n, 'Fix login'));
    renderWithClient(<IssuesBoard boardId="brd" onOpenIssue={open} />, client({ updateIssue }));
    expect(await screen.findByText('Fix login')).toBeInTheDocument();
    expect(screen.getByRole('region', { name: 'In progress' })).toBeInTheDocument();
    await userEvent.selectOptions(screen.getByLabelText('Status for #1'), 'In progress');
    await waitFor(() => expect(updateIssue).toHaveBeenCalled());
    const request = (updateIssue.mock.calls[0] as unknown[])[0] as board.UpdateIssueRequest;
    expect(request).toMatchObject({ boardId: 'brd', issueId: 'iss-1', ifRevision: 3n });
    expect(request.patch?.workflowStepId).toBe('s-progress');
  });

  it('asks for the canonical issue before moving to a duplicate step', async () => {
    const closeIssue = vi.fn(async () => issue(1n, 'Fix login'));
    const updateIssue = vi.fn();
    renderWithClient(<IssuesBoard boardId="brd" onOpenIssue={open} />, client({ closeIssue, updateIssue }));
    await screen.findByText('Fix login');
    await userEvent.selectOptions(screen.getByLabelText('Status for #1'), 'Duplicate');
    expect(updateIssue).not.toHaveBeenCalled();
    await userEvent.type(await screen.findByLabelText('Canonical issue'), '2');
    await userEvent.click(screen.getByRole('button', { name: 'Mark as duplicate' }));
    await waitFor(() => expect(closeIssue).toHaveBeenCalled());
    expect((closeIssue.mock.calls[0] as unknown[])[0]).toMatchObject({
      issueId: 'iss-1',
      reason: board.IssueCloseReason.DUPLICATE,
      duplicateOf: '2',
      workflowStepId: 's-dup',
    });
  });

  it('reports partial bulk failures with each issue on its own revision', async () => {
    const updateIssue = vi.fn(async (request: board.UpdateIssueRequest) => {
      if (request.issueId === 'iss-2') throw new Error('revision conflict');
      return issue(1n, 'Fix login');
    });
    renderWithClient(<IssuesBoard boardId="brd" onOpenIssue={open} />, client({ updateIssue }));
    await screen.findByText('Fix login');
    expect(screen.queryByRole('region', { name: 'Bulk actions' })).not.toBeInTheDocument();
    await userEvent.click(screen.getByLabelText('Select #1'));
    await userEvent.click(screen.getByLabelText('Select #2'));
    await userEvent.selectOptions(screen.getByLabelText('Bulk action'), 'addLabel');
    await userEvent.type(screen.getByLabelText('Bulk value'), 'urgent');
    await userEvent.click(screen.getByRole('button', { name: 'Apply to selected' }));
    expect(await screen.findByText('1 of 2 issues updated.')).toBeInTheDocument();
    expect(screen.getByText(/#2 revision conflict/)).toBeInTheDocument();
    const first = (updateIssue.mock.calls[0] as unknown[])[0] as board.UpdateIssueRequest;
    expect(first.patch?.labels?.values).toEqual(['urgent']);
    expect(first.ifRevision).toBe(3n);
  });

  it('applies a shared field in bulk as soon as it is edited', async () => {
    const updateIssue = vi.fn(async () => issue(1n, 'Fix login'));
    const owner = create(board.TenantIssueDefinitionSchema, {
      id: 'f-owner',
      name: 'Owner',
      definition: { case: 'field', value: { kind: { case: 'text', value: {} } } },
    });
    const listTenantIssueDefinitions = vi.fn(async () =>
      create(board.TenantIssueDefinitionsSchema, { entries: [owner] }),
    );
    renderWithClient(
      <IssuesBoard boardId="brd" onOpenIssue={open} />,
      client({ updateIssue, listTenantIssueDefinitions }),
    );
    await screen.findByText('Fix login');
    await userEvent.click(screen.getByLabelText('Select #1'));
    await userEvent.selectOptions(screen.getByLabelText('Bulk action'), 'sharedFields');
    expect(await screen.findByLabelText('Apply Owner')).not.toBeChecked();
    await userEvent.type(screen.getByLabelText('Owner'), 'platform');
    expect(screen.getByLabelText('Apply Owner')).toBeChecked();
    await userEvent.click(screen.getByRole('button', { name: 'Apply to selected' }));
    await waitFor(() => expect(updateIssue).toHaveBeenCalled());
    const request = (updateIssue.mock.calls[0] as unknown[])[0] as board.UpdateIssueRequest;
    expect(request.patch?.tenantFields['f-owner']?.value).toEqual({ case: 'text', value: 'platform' });
  });

  it('asks for a value or a shared field before a bulk change', async () => {
    const updateIssue = vi.fn(async () => issue(1n, 'Fix login'));
    renderWithClient(<IssuesBoard boardId="brd" onOpenIssue={open} />, client({ updateIssue }));
    await screen.findByText('Fix login');
    await userEvent.click(screen.getByLabelText('Select #1'));
    await userEvent.selectOptions(screen.getByLabelText('Bulk action'), 'addLabel');
    await userEvent.type(screen.getByLabelText('Bulk value'), '   ');
    await userEvent.click(screen.getByRole('button', { name: 'Apply to selected' }));
    expect(screen.getByRole('alert')).toHaveTextContent('Enter a label.');
    await userEvent.selectOptions(screen.getByLabelText('Bulk action'), 'sharedFields');
    await userEvent.click(screen.getByRole('button', { name: 'Apply to selected' }));
    expect(screen.getByRole('alert')).toHaveTextContent('Choose a shared type or field to apply.');
    expect(updateIssue).not.toHaveBeenCalled();
  });

  it('shows plain columns when a deleted field leaves only name-keyed values', async () => {
    const view = create(board.IssueViewSchema, {
      viewId: 'v1',
      name: 'Grouped by gone field',
      scope: 'personal',
      layout: 'board',
      presentation: { multiSelectSwimlane: { field: { case: 'boardFieldId', value: 'field-gone' } } },
    });
    const stored = issue(1n, 'Fix login', {
      fields: { Areas: { value: { case: 'multiSelect', value: { values: ['ui'] } } } },
    });
    renderWithClient(
      <IssuesBoard boardId="brd" onOpenIssue={open} />,
      client({ listIssueViews: vi.fn(async () => create(board.IssueViewsSchema, { views: [view] })) }, [stored]),
    );
    await screen.findByText('Fix login');
    await userEvent.click(screen.getByRole('button', { name: 'Grouped by gone field' }));
    expect(await screen.findByText('Saved swimlane field is unavailable.')).toBeInTheDocument();
    expect(screen.queryByText('No selection')).not.toBeInTheDocument();
    expect(screen.getByText('Fix login')).toBeInTheDocument();
  });

  it('keeps the bulk status list free of duplicate steps', async () => {
    renderWithClient(<IssuesBoard boardId="brd" onOpenIssue={open} />, client());
    await screen.findByText('Fix login');
    await userEvent.click(screen.getByLabelText('Select #1'));
    const status = screen.getByLabelText('Bulk status');
    expect(within(status).queryByRole('option', { name: 'Duplicate' })).not.toBeInTheDocument();
    expect(within(status).getByRole('option', { name: 'Done' })).toBeInTheDocument();
  });

  it('embeds the sort in the query, loads more pages and keeps one visible column', async () => {
    const getRepositoryBoard = vi
      .fn()
      .mockResolvedValueOnce(repositoryBoard([issue(1n, 'Fix login')], 'page-2'))
      .mockResolvedValue(repositoryBoard([issue(2n, 'Write docs')]));
    renderWithClient(<IssuesBoard boardId="brd" onOpenIssue={open} />, client({ getRepositoryBoard }));
    await screen.findByText('Fix login');
    await userEvent.click(screen.getByRole('button', { name: 'Load more issues' }));
    expect(await screen.findByText('Write docs')).toBeInTheDocument();
    expect(getRepositoryBoard.mock.calls[1]![0]).toMatchObject({ pageToken: 'page-2', pageSize: 60 });
    await userEvent.selectOptions(screen.getByLabelText('Sort issues'), 'Newest first');
    await waitFor(() => expect(getRepositoryBoard.mock.calls.at(-1)![0]).toMatchObject({ query: 'sort:created-desc' }));
  });

  it('opens an issue', async () => {
    const onOpen = vi.fn();
    renderWithClient(<IssuesBoard boardId="brd" onOpenIssue={onOpen} />, client());
    await userEvent.click(await screen.findByRole('button', { name: /Fix login/ }));
    expect(onOpen).toHaveBeenCalledWith('brd', 'iss-1');
  });

  it('restores a saved view and pins it', async () => {
    const view = create(board.IssueViewSchema, {
      viewId: 'v1',
      scope: 'personal',
      name: 'Triage',
      query: 'label:bug',
      layout: 'list',
      revision: 2n,
    });
    const setIssueViewPin = vi.fn(async () => view);
    const searchIssues = vi.fn(async () => create(board.IssuePageSchema, { issues: [issue(5n, 'Bug five')] }));
    renderWithClient(
      <IssuesBoard boardId="brd" onOpenIssue={open} />,
      client({
        listIssueViews: vi.fn(async () => create(board.IssueViewsSchema, { views: [view] })),
        setIssueViewPin,
        searchIssues,
      }),
    );
    await userEvent.click(await screen.findByRole('button', { name: 'Triage' }));
    expect(await screen.findByText('Bug five')).toBeInTheDocument();
    expect((searchIssues.mock.calls[0] as unknown[])[0]).toMatchObject({ query: 'label:bug' });
    await userEvent.click(screen.getByRole('button', { name: 'Pin Triage' }));
    await waitFor(() => expect(setIssueViewPin).toHaveBeenCalled());
    expect((setIssueViewPin.mock.calls[0] as unknown[])[0]).toMatchObject({
      viewId: 'v1',
      pinned: true,
      ifRevision: 2n,
    });
  });

  it('fetches again when a saved view with the same query has a different filter', async () => {
    const view = (viewId: string, name: string, label: string) =>
      create(board.IssueViewSchema, {
        viewId,
        scope: 'personal',
        name,
        query: 'is:open',
        layout: 'list',
        filter: { labels: [label] },
        revision: 1n,
      });
    const searchIssues = vi.fn(async () => create(board.IssuePageSchema, { issues: [] }));
    renderWithClient(
      <IssuesBoard boardId="brd" onOpenIssue={open} />,
      client({
        listIssueViews: vi.fn(async () =>
          create(board.IssueViewsSchema, { views: [view('v1', 'Bugs', 'bug'), view('v2', 'Docs', 'docs')] }),
        ),
        searchIssues,
      }),
    );
    await userEvent.click(await screen.findByRole('button', { name: 'Bugs' }));
    await waitFor(() =>
      expect(searchIssues).toHaveBeenCalledWith(
        expect.objectContaining({ filter: expect.objectContaining({ labels: ['bug'] }) }),
        expect.anything(),
      ),
    );
    await userEvent.click(screen.getByRole('button', { name: 'Docs' }));
    await waitFor(() =>
      expect(searchIssues).toHaveBeenCalledWith(
        expect.objectContaining({ filter: expect.objectContaining({ labels: ['docs'] }) }),
        expect.anything(),
      ),
    );
  });

  it('creates an issue on the chosen workflow step', async () => {
    const createIssue = vi.fn(async () => issue(9n, 'New thing'));
    const onOpen = vi.fn();
    renderWithClient(<IssuesBoard boardId="brd" onOpenIssue={onOpen} />, client({ createIssue }));
    await screen.findByText('Fix login');
    await userEvent.click(screen.getByRole('button', { name: 'New issue' }));
    const dialog = await screen.findByRole('dialog');
    const status = within(dialog).getByLabelText('Status');
    expect(within(status).queryByRole('option', { name: 'Done' })).not.toBeInTheDocument();
    await userEvent.type(within(dialog).getByLabelText('Title'), 'New thing');
    await userEvent.selectOptions(status, 'In review');
    await userEvent.click(within(dialog).getByRole('button', { name: 'Create issue' }));
    await waitFor(() => expect(createIssue).toHaveBeenCalled());
    expect((createIssue.mock.calls[0] as unknown[])[0]).toMatchObject({
      boardId: 'brd',
      title: 'New thing',
      workflowStepId: 's-review',
    });
    await waitFor(() => expect(onOpen).toHaveBeenCalledWith('brd', 'iss-9'));
  });
});
