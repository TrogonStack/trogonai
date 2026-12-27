import { create } from '@bufbuild/protobuf';
import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { board } from '@trogonai/proto';
import { describe, expect, it, vi } from 'vitest';

import { IssuesBoard } from './board-view';
import { issue, renderWithClient, repositoryBoard, workflow, type FakeClient } from './test-support';

function client(overrides: FakeClient = {}): FakeClient {
  const issues = [issue(1n, 'Fix login')];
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
const rail = () => within(screen.getByRole('navigation', { name: 'Saved views' }));

const planning = create(board.IssueViewSchema, {
  viewId: 'plan',
  scope: 'shared',
  name: 'Repository planning',
  query: 'plan',
  layout: 'board',
  revision: 7n,
  filter: { channel: 'ops' },
});
const mine = create(board.IssueViewSchema, { viewId: 'mine', scope: 'personal', name: 'Mine', layout: 'board' });

describe('editing saved views', () => {
  it('updates the active view in place at its scope, filter and revision', async () => {
    let views = [planning, mine];
    const saveIssueView = vi.fn(async (request: board.SaveIssueViewRequest) => {
      const saved = create(board.IssueViewSchema, {
        ...planning,
        name: request.name,
        revision: request.ifRevision + 1n,
      });
      views = [saved, mine];
      return saved;
    });
    renderWithClient(
      <IssuesBoard boardId="brd" onOpenIssue={open} />,
      client({ listIssueViews: async () => ({ views }), saveIssueView }),
    );
    expect(await screen.findByRole('button', { name: 'Repository planning' })).toHaveAccessibleDescription(
      'Shared view',
    );
    expect(screen.getByRole('button', { name: 'Mine' })).toHaveAccessibleDescription('Personal view');
    await click('Repository planning');
    await click('Save view');
    let dialog = within(await screen.findByRole('dialog'));
    expect(dialog.getByLabelText('View name')).toHaveValue('Repository planning');
    expect(dialog.getByLabelText('View scope')).toHaveValue('shared');
    expect(dialog.getByLabelText('View scope')).toBeDisabled();
    await userEvent.clear(dialog.getByLabelText('View name'));
    await userEvent.type(dialog.getByLabelText('View name'), 'Planning');
    await userEvent.click(dialog.getByRole('button', { name: 'Save view' }));
    await screen.findByRole('button', { name: 'Planning' });
    expect(saveIssueView.mock.calls[0]![0]).toMatchObject({
      boardId: 'brd',
      scope: 'shared',
      viewId: 'plan',
      name: 'Planning',
      query: 'plan',
      ifRevision: 7n,
      filter: { channel: 'ops' },
    });
    await click('Save view');
    dialog = within(await screen.findByRole('dialog'));
    expect(dialog.getByLabelText('View name')).toHaveValue('Planning');
    await userEvent.click(dialog.getByRole('button', { name: 'Save view' }));
    await waitFor(() => expect(saveIssueView).toHaveBeenCalledTimes(2));
    expect(saveIssueView.mock.calls[1]![0]).toMatchObject({ viewId: 'plan', ifRevision: 8n });
  });

  it('pins a just saved view at its saved revision, even when the list fails to reload', async () => {
    const listIssueViews = vi
      .fn()
      .mockResolvedValueOnce({ views: [planning] })
      // The reload answers after the board has rendered the saved view.
      .mockImplementation(async () => {
        await new Promise((resolve) => setTimeout(resolve, 50));
        throw new Error('views unavailable');
      });
    const saveIssueView = vi.fn(async (request: board.SaveIssueViewRequest) =>
      create(board.IssueViewSchema, { ...planning, name: request.name, revision: request.ifRevision + 1n }),
    );
    const setIssueViewPin = vi.fn(async (request: board.SetIssueViewPinRequest) =>
      create(board.IssueViewSchema, { ...planning, pinned: request.pinned, revision: request.ifRevision + 1n }),
    );
    renderWithClient(
      <IssuesBoard boardId="brd" onOpenIssue={open} />,
      client({ listIssueViews, saveIssueView, setIssueViewPin }),
    );
    await click('Repository planning');
    await click('Save view');
    const dialog = within(await screen.findByRole('dialog'));
    await userEvent.click(dialog.getByRole('button', { name: 'Save view' }));
    await waitFor(() => expect(screen.queryByRole('dialog')).not.toBeInTheDocument());
    await click('Pin view');
    await waitFor(() => expect(setIssueViewPin).toHaveBeenCalled());
    expect(setIssueViewPin.mock.calls[0]![0]).toMatchObject({ viewId: 'plan', ifRevision: 8n, pinned: true });
  });

  it.each(['succeeds', 'fails'])(
    'disables pinning a view while its save is pending, until the save %s',
    async (end) => {
      let views = [planning, mine];
      let finishSave = (_saved: board.IssueView) => {};
      let failSave = (_error: Error) => {};
      const saving = new Promise<board.IssueView>((resolve, reject) => {
        finishSave = resolve;
        failSave = reject;
      });
      const setIssueViewPin = vi.fn(async (request: board.SetIssueViewPinRequest) =>
        create(board.IssueViewSchema, { ...planning, pinned: request.pinned, revision: request.ifRevision + 1n }),
      );
      renderWithClient(
        <IssuesBoard boardId="brd" onOpenIssue={open} />,
        client({ listIssueViews: async () => ({ views }), saveIssueView: () => saving, setIssueViewPin }),
      );
      await click('Repository planning');
      await click('Save view');
      const dialog = within(await screen.findByRole('dialog'));
      await userEvent.click(dialog.getByRole('button', { name: 'Save view' }));
      // Closing the dialog leaves the save running and the pin controls within reach.
      await userEvent.keyboard('{Escape}');
      await waitFor(() => expect(screen.queryByRole('dialog')).not.toBeInTheDocument());
      const pins = ['Pin view', 'Pin Repository planning'].map((name) => screen.getByRole('button', { name }));
      for (const pin of pins) {
        expect(pin).toBeDisabled();
        expect(pin).toHaveAccessibleDescription('Wait for the view to finish saving');
      }
      expect(screen.getByRole('button', { name: 'Pin Mine' })).toBeEnabled();

      if (end === 'succeeds') {
        const saved = create(board.IssueViewSchema, { ...planning, revision: 8n });
        views = [saved, mine];
        finishSave(saved);
      } else {
        failSave(new Error('save refused'));
      }
      for (const pin of pins) {
        await waitFor(() => expect(pin).toBeEnabled());
        expect(pin).not.toHaveAccessibleDescription();
      }
      await click('Pin view');
      await waitFor(() => expect(setIssueViewPin).toHaveBeenCalled());
      expect(setIssueViewPin.mock.calls[0]![0]).toMatchObject({
        viewId: 'plan',
        ifRevision: end === 'succeeds' ? 8n : 7n,
      });
    },
  );

  it('creates a new view with the chosen scope when no view is active', async () => {
    const saveIssueView = vi.fn(async (request: board.SaveIssueViewRequest) =>
      create(board.IssueViewSchema, { viewId: request.viewId, scope: request.scope, name: request.name, revision: 1n }),
    );
    renderWithClient(
      <IssuesBoard boardId="brd" onOpenIssue={open} />,
      client({ listIssueViews: async () => ({ views: [planning] }), saveIssueView }),
    );
    await screen.findByRole('button', { name: 'Repository planning' });
    await click('Save view');
    const dialog = within(await screen.findByRole('dialog'));
    expect(dialog.getByLabelText('View name')).toHaveValue('');
    expect(dialog.getByLabelText('View scope')).toBeEnabled();
    await userEvent.type(dialog.getByLabelText('View name'), 'Fresh');
    await userEvent.click(dialog.getByRole('button', { name: 'Save view' }));
    await waitFor(() => expect(saveIssueView).toHaveBeenCalled());
    const request = saveIssueView.mock.calls[0]![0];
    expect(request).toMatchObject({ scope: 'personal', ifRevision: 0n, name: 'Fresh' });
    expect(request.viewId).not.toBe('plan');
  });
});

describe('collapsed view rail', () => {
  it('shows only pinned views and drops an unpinned shortcut immediately', async () => {
    const release = create(board.IssueViewSchema, {
      viewId: 'release',
      scope: 'shared',
      name: 'Release plan',
      layout: 'board',
      revision: 4n,
      pinned: true,
    });
    const listIssueViews = vi
      .fn()
      .mockResolvedValueOnce({ views: [release, planning] })
      // Later reloads never answer, so the rail can only change from the pin response.
      .mockImplementation(() => new Promise(() => {}));
    const setIssueViewPin = vi.fn(async (request: board.SetIssueViewPinRequest) =>
      create(board.IssueViewSchema, { ...release, pinned: request.pinned, revision: 5n }),
    );
    renderWithClient(<IssuesBoard boardId="brd" onOpenIssue={open} />, client({ listIssueViews, setIssueViewPin }));
    await screen.findByRole('button', { name: 'Repository planning' });
    await click('Collapse saved views');
    expect(rail().queryByRole('button', { name: 'Repository planning' })).not.toBeInTheDocument();
    await userEvent.click(rail().getByRole('button', { name: 'Release plan' }));
    await click('Unpin view');
    await waitFor(() => expect(rail().queryByRole('button', { name: 'Release plan' })).not.toBeInTheDocument());
    expect(setIssueViewPin).toHaveBeenCalledWith({
      boardId: 'brd',
      scope: 'shared',
      viewId: 'release',
      ifRevision: 4n,
      pinned: false,
    });
    expect(screen.getByRole('button', { name: 'Pin view' })).toHaveAttribute('aria-pressed', 'false');
    await click('Expand saved views');
    expect(rail().getByRole('button', { name: 'Release plan' })).toHaveAttribute('aria-pressed', 'true');
    expect(rail().getByRole('button', { name: 'Repository planning' })).toBeVisible();
  });
});
