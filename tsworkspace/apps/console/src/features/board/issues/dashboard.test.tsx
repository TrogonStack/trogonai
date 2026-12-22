import { create } from '@bufbuild/protobuf';
import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { board } from '@trogonai/proto';
import { describe, expect, it, vi } from 'vitest';

import { DashboardDialog } from './dashboard';
import { issue, renderWithClient } from './test-support';

const found = (boardName: string, boardId: string, number: bigint, title: string) =>
  create(board.DiscoveredIssueSchema, { boardId, boardName, issue: issue(number, title) });

const saved = (rest: Parameters<typeof create<typeof board.IssueViewSchema>>[1]) =>
  create(board.IssueViewSchema, { viewId: 'v1', name: 'Follow my retries', layout: 'list', revision: 2n, ...rest });

function discover(...issues: board.DiscoveredIssue[]) {
  return vi.fn(async () => create(board.DiscoveredIssuePageSchema, { issues }));
}

describe('DashboardDialog', () => {
  it('lists every readable issue on open and opens the one chosen', async () => {
    const onOpenIssue = vi.fn();
    const onOpenChange = vi.fn();
    const discoverIssues = discover(found('Operations', 'ops-board', 1n, 'Trace the retry'));
    renderWithClient(<DashboardDialog open onOpenChange={onOpenChange} onOpenIssue={onOpenIssue} />, {
      listIssueViews: vi.fn(async () => create(board.IssueViewsSchema, {})),
      discoverIssues,
    });
    await userEvent.click(await screen.findByRole('button', { name: /Operations #1 · Trace the retry/ }));
    expect(discoverIssues).toHaveBeenCalledWith(
      expect.objectContaining({ inbox: board.IssueInboxScope.ALL, query: '' }),
      expect.anything(),
    );
    expect(onOpenChange).toHaveBeenCalledWith(false);
    expect(onOpenIssue).toHaveBeenCalledWith('ops-board', 'iss-1');
  });

  it('saves a view with its description and icon, and shows both on the saved view', async () => {
    const saveIssueView = vi.fn(async (request: board.SaveIssueViewRequest) =>
      saved({
        name: request.name,
        query: request.query,
        inbox: request.inbox,
        description: request.description,
        icon: request.icon,
      }),
    );
    let views: board.IssueView[] = [];
    renderWithClient(<DashboardDialog open onOpenChange={vi.fn()} onOpenIssue={vi.fn()} />, {
      listIssueViews: vi.fn(async () => create(board.IssueViewsSchema, { views })),
      discoverIssues: discover(),
      saveIssueView: vi.fn(async (request: board.SaveIssueViewRequest) => {
        const view = await saveIssueView(request);
        views = [view];
        return view;
      }),
    });
    const dialog = await screen.findByRole('dialog', { name: 'My issues' });
    await userEvent.selectOptions(within(dialog).getByLabelText('Inbox scope'), String(board.IssueInboxScope.CREATED));
    await userEvent.type(within(dialog).getByLabelText('Search all boards'), 'Trace the retry');
    await userEvent.type(within(dialog).getByLabelText('View name'), 'Follow my retries');
    await userEvent.type(within(dialog).getByLabelText('View description'), 'Retries I reported');
    await userEvent.type(within(dialog).getByLabelText('View icon'), '★');
    await userEvent.click(within(dialog).getByRole('button', { name: 'Save personal view' }));
    await waitFor(() => expect(saveIssueView).toHaveBeenCalled());
    expect(saveIssueView.mock.calls[0]![0]).toMatchObject({
      name: 'Follow my retries',
      query: 'Trace the retry',
      inbox: board.IssueInboxScope.CREATED,
      description: 'Retries I reported',
      icon: '★',
      ifRevision: 0n,
    });
    const button = await within(dialog).findByRole('button', { name: 'Follow my retries' });
    expect(button).toHaveAttribute('title', 'Retries I reported');
    expect(button).toHaveTextContent('★');
    expect(within(dialog).getByRole('status')).toHaveTextContent('Personal view saved.');
  });

  it('searches and re-saves with the view filter it keeps', async () => {
    const filter = create(board.IssueFilterSchema, { channel: 'ops' });
    const view = saved({ query: 'retry', inbox: board.IssueInboxScope.CREATED, filter, layout: 'board' });
    const discoverIssues = discover();
    const saveIssueView = vi.fn(async () => view);
    renderWithClient(<DashboardDialog open onOpenChange={vi.fn()} onOpenIssue={vi.fn()} />, {
      listIssueViews: vi.fn(async () => create(board.IssueViewsSchema, { views: [view] })),
      discoverIssues,
      saveIssueView,
    });
    const dialog = await screen.findByRole('dialog', { name: 'My issues' });
    await userEvent.click(await within(dialog).findByRole('button', { name: 'Follow my retries' }));
    expect(within(dialog).getByLabelText('Search all boards')).toHaveValue('retry');
    expect(within(dialog).getByLabelText('Inbox scope')).toHaveValue(String(board.IssueInboxScope.CREATED));
    await waitFor(() =>
      expect(discoverIssues).toHaveBeenLastCalledWith(
        expect.objectContaining({ query: 'retry', filter: expect.objectContaining({ channel: 'ops' }) }),
        expect.anything(),
      ),
    );
    await userEvent.click(within(dialog).getByRole('button', { name: 'Save personal view' }));
    await waitFor(() => expect(saveIssueView).toHaveBeenCalled());
    expect((saveIssueView.mock.calls[0] as unknown[])[0]).toMatchObject({
      viewId: 'v1',
      ifRevision: 2n,
      layout: 'board',
      filter: expect.objectContaining({ channel: 'ops' }),
    });
  });

  it('duplicates a view with the server name and deletes a view after confirmation', async () => {
    const view = saved({});
    const copy = saved({ viewId: 'v2', name: 'Copy of Follow my retries', revision: 1n });
    const duplicateDashboardView = vi.fn(async () => copy);
    const deleteIssueView = vi.fn(async () => create(board.DeletedIssueViewSchema, {}));
    renderWithClient(<DashboardDialog open onOpenChange={vi.fn()} onOpenIssue={vi.fn()} />, {
      listIssueViews: vi.fn(async () => create(board.IssueViewsSchema, { views: [view] })),
      discoverIssues: discover(),
      duplicateDashboardView,
      deleteIssueView,
    });
    const dialog = await screen.findByRole('dialog', { name: 'My issues' });
    await userEvent.click(await within(dialog).findByRole('button', { name: 'Follow my retries' }));
    await userEvent.click(within(dialog).getByRole('button', { name: 'Duplicate view' }));
    await waitFor(() => expect(within(dialog).getByLabelText('View name')).toHaveValue('Copy of Follow my retries'));
    const request = (duplicateDashboardView.mock.calls[0] as unknown[])[0] as board.DuplicateDashboardViewRequest;
    expect(request).toMatchObject({ sourceViewId: 'v1', ifRevision: 2n });
    expect(request).not.toHaveProperty('name');
    await userEvent.click(within(dialog).getByRole('button', { name: 'Delete personal view' }));
    expect(deleteIssueView).not.toHaveBeenCalled();
    await userEvent.click(await screen.findByRole('button', { name: 'Delete view' }));
    await waitFor(() => expect(deleteIssueView).toHaveBeenCalled());
    expect((deleteIssueView.mock.calls[0] as unknown[])[0]).toMatchObject({ viewId: 'v2', ifRevision: 1n });
    await waitFor(() => expect(within(dialog).getByLabelText('View name')).toHaveValue(''));
  });
});
