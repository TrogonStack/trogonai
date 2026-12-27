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
    getBoard: vi.fn(async () => create(board.BoardSchema, { id: 'brd', name: 'Main' })),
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
      duplicateOfIssueId: '2',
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
      id: defId.owner,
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
    expect(request.patch?.tenantFields[defId.owner]?.value).toEqual({ case: 'text', value: 'platform' });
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

describe('repository views', () => {
  const click = async (name: string) => userEvent.click(await screen.findByRole('button', { name }));

  it.each(['personal', 'shared'])(
    'saves a %s search with its card fields, restores it and confirms deletion',
    async (scope) => {
      let views: board.IssueView[] = [];
      const saveIssueView = vi.fn(async (request: board.SaveIssueViewRequest) => {
        const saved = create(board.IssueViewSchema, {
          viewId: request.viewId,
          scope: request.scope,
          name: request.name,
          query: request.query,
          layout: request.layout,
          presentation: request.presentation,
          inbox: request.inbox,
          revision: 5n,
        });
        views = [saved];
        return saved;
      });
      const deleteIssueView = vi.fn(async () => {
        views = [];
      });
      const row = issue(1n, 'Cache', {
        labels: ['triage'],
        channel: 'reports',
        milestone: 'Winter',
        assignees: ['ada'],
        issueType: 'Defect',
      });
      const getRepositoryBoard = vi.fn(async () => repositoryBoard([row]));
      renderWithClient(
        <IssuesBoard boardId="brd" onOpenIssue={open} />,
        client({ getRepositoryBoard, listIssueViews: async () => ({ views }), saveIssueView, deleteIssueView }),
      );
      await screen.findByText('Cache');
      fireEvent.change(screen.getByLabelText('Search issues'), { target: { value: 'cache' } });
      await click('Search');
      await userEvent.selectOptions(screen.getByLabelText('Sort issues'), 'Oldest first');
      await click('View options');
      await userEvent.selectOptions(screen.getByLabelText('Swimlanes'), 'Channel');
      for (const name of ['Duplicate', 'Labels', 'Assignees', 'Milestone', 'Issue type'])
        await userEvent.click(screen.getByLabelText(name, { selector: 'input' }));
      await click('Done');
      const group = within(await screen.findByRole('group', { name: 'reports' }));
      expect(group.getAllByRole('region')).toHaveLength(6);
      expect(group.queryByText('triage')).not.toBeInTheDocument();
      for (const value of ['Winter', 'ada', 'Defect']) expect(group.getByText(value)).toBeVisible();
      await click('Save view');
      const dialog = within(await screen.findByRole('dialog'));
      fireEvent.change(dialog.getByLabelText('View name'), { target: { value: 'Cache triage' } });
      await userEvent.selectOptions(dialog.getByLabelText('View scope'), scope);
      await userEvent.click(dialog.getByRole('button', { name: 'Save view' }));
      await screen.findByText('Cache triage');
      const request = saveIssueView.mock.calls[0]![0];
      expect(request).toMatchObject({
        scope,
        boardId: 'brd',
        query: 'cache sort:created-asc',
        ifRevision: 0n,
        layout: 'board',
        presentation: {
          swimlane: board.RepositorySwimlane.CHANNEL,
          hiddenWorkflowStepIds: ['s-dup'],
          showLabels: false,
          showAssignees: true,
          showMilestone: true,
          showIssueType: true,
        },
      });
      await click('All issues');
      expect(screen.getByLabelText('Search issues')).toHaveValue('');
      await click('Cache triage');
      expect(screen.getByLabelText('Sort issues')).toHaveDisplayValue('Oldest first');
      expect(screen.getByLabelText('Search issues')).toHaveValue('cache');
      expect(await screen.findByRole('group', { name: 'reports' })).toHaveTextContent('Winter');
      await click('Delete Cache triage');
      expect(deleteIssueView).not.toHaveBeenCalled();
      await click('Delete view');
      await waitFor(() => expect(screen.queryByText('Cache triage')).not.toBeInTheDocument());
      expect(deleteIssueView).toHaveBeenCalledWith({ boardId: 'brd', scope, viewId: request.viewId, ifRevision: 5n });
      expect(screen.getByLabelText('Search issues')).toHaveValue('');
    },
  );

  it('keeps the pinned shared view accessible when collapsed and appends list pages in order', async () => {
    let view = create(board.IssueViewSchema, {
      scope: 'shared',
      name: 'Release plan',
      layout: 'list',
      viewId: 'r',
      revision: 5n,
      pinned: true,
      query: 'plan sort:created-asc',
      filter: { channel: 'ops' },
    });
    const searchIssues = vi.fn(async ({ pageToken }: board.SearchIssuesRequest) =>
      pageToken ? { issues: [issue(2n, 'Second')] } : { issues: [issue(1n, 'First')], nextPageToken: 'next' },
    );
    const setIssueViewPin = vi.fn(async ({ pinned }: board.SetIssueViewPinRequest) => (view = { ...view, pinned }));
    renderWithClient(
      <IssuesBoard boardId="brd" onOpenIssue={open} />,
      client({
        listIssueViews: async () => ({ views: [view] }),
        searchIssues,
        setIssueViewPin,
      }),
    );
    await click('Collapse saved views');
    await click('Release plan');
    await click('Load more issues');
    const second = await screen.findByText('Second');
    expect(screen.getByText('First').compareDocumentPosition(second) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    expect(searchIssues.mock.calls.at(-1)![0]).toMatchObject({
      filter: { channel: 'ops' },
      query: 'plan sort:created-asc',
      pageToken: 'next',
    });
    await click('Expand saved views');
    await click('Unpin Release plan');
    await screen.findByRole('button', { name: 'Pin Release plan' });
    expect(setIssueViewPin).toHaveBeenCalledWith({
      boardId: 'brd',
      scope: 'shared',
      viewId: 'r',
      ifRevision: 5n,
      pinned: false,
    });
    expect(screen.getByRole('button', { name: 'Release plan' })).toBeVisible();
  });

  it('keeps one column visible and synchronizes selection across shared multi-select lanes', async () => {
    const row = issue(1n, 'Release', {
      tenantFields: {
        [defId.platforms]: { value: { case: 'multiSelect', value: { values: [optId.mac, optId.linux] } } },
      },
    });
    renderWithClient(
      <IssuesBoard boardId="brd" onOpenIssue={open} />,
      client({ listTenantIssueDefinitions: async () => definitions() }, [row, issue(2n, 'No target')]),
    );
    await screen.findByText('Release');
    await click('View options');
    await userEvent.selectOptions(screen.getByLabelText('Swimlanes'), 'Platforms (shared)');
    for (const name of ['Backlog', 'In progress', 'In review', 'Done', 'Not planned', 'Duplicate'])
      await userEvent.click(screen.getByLabelText(name, { selector: 'input' }));
    expect(screen.getByRole('checkbox', { name: 'Todo' })).toBeDisabled();
    await click('Done');
    const lane = (name: string) => within(screen.getByRole('group', { name }));
    expect(lane('No selection').getByText('No target')).toBeVisible();
    expect(screen.queryByRole('group', { name: 'Private platform' })).not.toBeInTheDocument();
    const linux = lane('Linux').getByLabelText('Select #1');
    const mac = lane('macOS').getByLabelText('Select #1');
    await userEvent.click(linux);
    expect(mac).toBeChecked();
    expect(screen.getByText('1 selected')).toBeVisible();
    await userEvent.click(mac);
    expect(linux).not.toBeChecked();
  });
});

describe('bulk updates', () => {
  it.each([
    ['status', 'In progress', { workflowStepId: 's-progress' }],
    ['addLabel', 'new', { labels: { values: ['existing', 'old', 'new'] } }],
    ['removeLabel', 'old', { labels: { values: ['existing'] } }],
    ['removeAssignee', 'ada', { assignees: { values: ['bea'] } }],
    ['milestone', 'Winter', { milestoneChange: { case: 'milestone', value: 'Winter' } }],
    ['clearMilestone', '', { milestoneChange: { case: 'clearMilestone' } }],
  ] as const)('applies %s to the selected revision and clears selection', async (kind, value, patch) => {
    const updateIssue = vi.fn();
    renderWithClient(
      <IssuesBoard boardId="brd" onOpenIssue={open} />,
      client({ updateIssue }, [
        issue(1n, 'One', { revision: 8n, assignees: ['ada', 'bea'], labels: ['existing', 'old'], milestone: 'Fall' }),
        issue(2n, 'Two'),
      ]),
    );
    await userEvent.click(await screen.findByLabelText('Select #1'));
    await userEvent.selectOptions(screen.getByLabelText('Bulk action'), kind);
    if (kind === 'status') await userEvent.selectOptions(screen.getByLabelText('Bulk status'), value);
    else if (value) await userEvent.type(screen.getByLabelText('Bulk value'), value);
    await userEvent.click(screen.getByRole('button', { name: 'Apply to selected' }));
    expect(await screen.findByText('1 of 1 issues updated.')).toBeVisible();
    expect(updateIssue).toHaveBeenCalledTimes(1);
    expect(updateIssue.mock.calls[0]![0]).toMatchObject({ boardId: 'brd', issueId: 'iss-1', ifRevision: 8n, patch });
    expect(screen.getByLabelText('Select #1')).not.toBeChecked();
  });

  it('reports a revoked grant without losing the other assignment', async () => {
    const assignIssue = vi.fn(async (request: board.AssignIssueRequest) => {
      if (request.issueId === 'iss-2') throw new Error('Access revoked');
    });
    renderWithClient(
      <IssuesBoard boardId="brd" onOpenIssue={open} />,
      client({ assignIssue }, [issue(1n, 'One'), issue(2n, 'Two', { revision: 6n })]),
    );
    for (const n of [1, 2]) await userEvent.click(await screen.findByLabelText('Select #' + n));
    await userEvent.selectOptions(screen.getByLabelText('Bulk action'), 'addAssignee');
    await userEvent.type(screen.getByLabelText('Bulk value'), 'ada');
    await userEvent.click(screen.getByText('Apply to selected'));
    expect(await screen.findByText('1 of 2 issues updated.')).toBeVisible();
    expect(screen.getByText(/#2 Access revoked/)).toBeVisible();
    expect(assignIssue).toHaveBeenCalledWith(
      expect.objectContaining({ issueId: 'iss-1', ifRevision: 3n, principalId: 'ada' }),
    );
    expect(assignIssue).toHaveBeenCalledWith(
      expect.objectContaining({ issueId: 'iss-2', ifRevision: 6n, principalId: 'ada' }),
    );
  });

  it('changes only explicitly selected shared fields', async () => {
    const updateIssue = vi.fn();
    renderWithClient(
      <IssuesBoard boardId="brd" onOpenIssue={open} />,
      client({ updateIssue, listTenantIssueDefinitions: async () => definitions() }),
    );
    await userEvent.click(await screen.findByLabelText('Select #1'));
    await userEvent.selectOptions(screen.getByLabelText('Bulk action'), 'sharedFields');
    await userEvent.selectOptions(await screen.findByLabelText('Shared type change'), 'Bug');
    await userEvent.click(screen.getByLabelText('Apply Platforms'));
    await userEvent.click(screen.getByLabelText('macOS'));
    await userEvent.click(screen.getByText('Apply to selected'));
    await screen.findByText('1 of 1 issues updated.');
    const patch = updateIssue.mock.calls[0]![0].patch;
    expect(patch.tenantTypeChange).toEqual({ case: 'tenantTypeId', value: defId.defect });
    expect(Object.keys(patch.tenantFields)).toEqual([defId.platforms]);
    expect(patch.tenantFields[defId.platforms].value.value.values).toEqual([optId.mac]);
    expect(patch.clearTenantFields).toEqual([]);
  });
});

it('creates a typed issue with pinned dates, choice hints and multiple shared options', async () => {
  const createIssue = vi.fn(async (_request: board.CreateIssueRequest) => issue(3n, 'Release'));
  renderWithClient(
    <IssuesBoard boardId="brd" onOpenIssue={open} />,
    client({ createIssue, listTenantIssueDefinitions: async () => definitions() }),
  );
  await screen.findByText('Fix login');
  await userEvent.click(screen.getByText('New issue'));
  const form = within(await screen.findByRole('dialog'));
  expect(
    within(form.getByLabelText('Status'))
      .getAllByRole('option')
      .map((o) => o.textContent),
  ).toEqual(['Backlog', 'Todo', 'In progress', 'In review']);
  await userEvent.type(form.getByLabelText('Title'), 'Release');
  await userEvent.type(form.getByLabelText('Channel'), 'eng');
  await userEvent.selectOptions(form.getByLabelText('Shared issue type'), 'Feature');
  await userEvent.type(form.getByLabelText('Target date'), '2026-12-11');
  await userEvent.selectOptions(form.getByLabelText('Shared issue type'), 'Bug');
  await userEvent.selectOptions(form.getByLabelText('Urgency'), 'High');
  expect(form.getByText('Act today')).toBeVisible();
  await userEvent.click(form.getByLabelText('Linux'));
  await userEvent.click(form.getByLabelText('macOS'));
  await userEvent.click(form.getByText('Create issue'));
  await waitFor(() => expect(createIssue).toHaveBeenCalled());
  expect(createIssue.mock.calls[0]![0]).toMatchObject({
    channel: 'eng',
    tenantTypeId: defId.defect,
    tenantFields: {
      [defId.target]: { value: { case: 'date', value: '2026-12-11' } },
      [defId.urgency]: { value: { case: 'singleSelect', value: optId.urgent } },
      [defId.platforms]: { value: { case: 'multiSelect', value: { values: [optId.linux, optId.mac] } } },
    },
  });
});

describe('saved field swimlanes', () => {
  const savedView = (field: board.MultiSelectSwimlane['field']) =>
    create(board.IssueViewSchema, {
      viewId: 'lanes',
      scope: 'shared',
      name: 'Grouped',
      layout: 'board',
      revision: 1n,
      presentation: { multiSelectSwimlane: { field } },
    });
  const regions = (name: string) =>
    create(board.IssueMetadataListSchema, {
      entries: [
        { id: 'regions', name, definition: { case: 'multiSelectField', value: { options: ['East', 'West'] } } },
      ],
    });
  const lane = (name: string) => within(screen.getByRole('group', { name }));

  it('groups a renamed board field by its current metadata name', async () => {
    const rows = [
      issue(1n, 'Rview first', {
        fields: { Territories: { value: { case: 'multiSelect', value: { values: ['West', 'East'] } } } },
      }),
      issue(2n, 'Rview second'),
    ];
    renderWithClient(
      <IssuesBoard boardId="brd" onOpenIssue={open} />,
      client(
        {
          listIssueViews: async () =>
            create(board.IssueViewsSchema, { views: [savedView({ case: 'boardFieldId', value: 'regions' })] }),
          listIssueMetadata: async () => regions('Territories'),
        },
        rows,
      ),
    );
    await userEvent.click(await screen.findByRole('button', { name: 'Grouped' }));
    expect(await screen.findByRole('group', { name: 'East' })).toBeVisible();
    expect(lane('West').getByText('Rview first')).toBeVisible();
    expect(lane('No selection').getByText('Rview second')).toBeVisible();
    expect(screen.queryByText('Saved swimlane field is unavailable.')).not.toBeInTheDocument();
    await userEvent.click(screen.getByRole('button', { name: 'View options' }));
    expect(screen.getByLabelText('Swimlanes')).toHaveDisplayValue('Territories');
  });

  it('names shared lanes with the options projected for the reader', async () => {
    const rows = [
      issue(1n, 'Rview first', {
        tenantSelectedOptions: {
          [defId.releaseTargets]: {
            options: [
              { id: optId.web, name: 'Browser' },
              { id: optId.ios, name: 'Mobile' },
            ],
          },
        },
      }),
      issue(2n, 'Rview second'),
    ];
    renderWithClient(
      <IssuesBoard boardId="brd" onOpenIssue={open} />,
      client(
        {
          listIssueViews: async () =>
            create(board.IssueViewsSchema, {
              views: [savedView({ case: 'tenantFieldId', value: defId.releaseTargets })],
            }),
        },
        rows,
      ),
    );
    await userEvent.click(await screen.findByRole('button', { name: 'Grouped' }));
    expect(await screen.findByRole('group', { name: 'Browser' })).toBeVisible();
    expect(lane('Mobile').getByText('Rview first')).toBeVisible();
    expect(lane('No selection').getByText('Rview second')).toBeVisible();
    expect(screen.queryByRole('group', { name: 'Private platform' })).not.toBeInTheDocument();
    expect(screen.queryByText('Saved swimlane field is unavailable.')).not.toBeInTheDocument();
  });
});
