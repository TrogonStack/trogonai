import { create } from '@bufbuild/protobuf';
import { screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { board } from '@trogonai/proto';
import { describe, expect, it, vi } from 'vitest';

import { IssueDetail } from './issue-detail';
import { issue, renderWithClient, workflow, type FakeClient } from './test-support';

const thread = (task?: string) =>
  create(board.ThreadSchema, {
    messages: [{ id: 'm0', author: 'a', content: { markdown: 'body' } }],
    task: task ? { state: task } : undefined,
  });

function client(overrides: FakeClient = {}): FakeClient {
  return {
    getIssue: vi.fn(async () => issue(7n, 'Seven', { body: 'Saved body' })),
    getBoardWorkflow: vi.fn(async () => workflow()),
    getIssueRelationships: vi.fn(async () => create(board.IssueRelationshipsSchema, {})),
    getThread: vi.fn(async () => thread()),
    explainAccess: vi.fn(async () => create(board.AccessDecisionSchema, { permissions: [] })),
    listIssueSuggestions: vi.fn(async () => create(board.IssueSuggestionPageSchema, {})),
    listTenantIssueDefinitions: vi.fn(async () => create(board.TenantIssueDefinitionsSchema, {})),
    listIssueMetadata: vi.fn(async () => create(board.IssueMetadataListSchema, {})),
    ...overrides,
  };
}

const props = { boardId: 'brd', issueId: 'iss-7', onOpenIssue: vi.fn(), onBack: vi.fn() };

describe('IssueDetail drafts', () => {
  it('keeps an unsaved draft through close, reopen and duplicate, then saves at the latest revision', async () => {
    let source = issue(7n, 'Seven', { body: 'Saved body' });
    const next = (rest: Parameters<typeof issue>[2]) =>
      (source = issue(7n, 'Seven', { body: 'Saved body', revision: source.revision + 1n, ...rest }));
    const updateIssue = vi.fn(async (request: board.UpdateIssueRequest) =>
      request.patch?.title
        ? next({ title: request.patch.title, body: request.patch.body })
        : next({ workflowStepId: request.patch?.workflowStepId }),
    );
    const closeIssue = vi.fn(async () =>
      next({ workflowStepId: 's-dup', status: board.IssueStatus.DUPLICATE, state: board.IssueState.CLOSED }),
    );
    renderWithClient(<IssueDetail {...props} />, client({ getIssue: async () => source, updateIssue, closeIssue }));
    const title = await screen.findByLabelText('Title');
    await userEvent.clear(title);
    await userEvent.type(title, 'Draft title still here');
    await userEvent.clear(screen.getByLabelText('Description'));
    await userEvent.type(screen.getByLabelText('Description'), 'Draft description survives status edits');

    const status = screen.getByLabelText('Status', { selector: '#issue-status' });
    await userEvent.selectOptions(status, 'Done');
    await waitFor(() => expect(status).toHaveValue('s-done'));
    await userEvent.selectOptions(status, 'Todo');
    await waitFor(() => expect(status).toHaveValue('s-todo'));
    await userEvent.selectOptions(status, 'Duplicate');
    await userEvent.type(await screen.findByLabelText('Canonical issue'), '1');
    await userEvent.click(screen.getByRole('button', { name: 'Mark as duplicate' }));
    await waitFor(() => expect(status).toHaveValue('s-dup'));

    expect(screen.getByLabelText('Title')).toHaveValue('Draft title still here');
    expect(screen.getByLabelText('Description')).toHaveValue('Draft description survives status edits');
    await userEvent.click(screen.getByRole('button', { name: 'Save issue' }));
    await waitFor(() => expect(updateIssue).toHaveBeenCalledTimes(3));
    expect(updateIssue.mock.calls[2]![0]).toMatchObject({
      ifRevision: 6n,
      patch: { title: 'Draft title still here', body: 'Draft description survives status edits' },
    });
    expect(await screen.findByText('Issue saved.')).toBeInTheDocument();
    expect(screen.getByLabelText('Title')).toHaveValue('Draft title still here');
  });

  it('refreshes an untouched form when the issue changes', async () => {
    let source = issue(7n, 'Seven');
    const updateIssue = vi.fn(
      async () => (source = issue(7n, 'Renamed elsewhere', { revision: 4n, workflowStepId: 's-done' })),
    );
    renderWithClient(<IssueDetail {...props} />, client({ getIssue: async () => source, updateIssue }));
    expect(await screen.findByLabelText('Title')).toHaveValue('Seven');
    await userEvent.selectOptions(screen.getByLabelText('Status', { selector: '#issue-status' }), 'Done');
    await waitFor(() => expect(screen.getByLabelText('Title')).toHaveValue('Renamed elsewhere'));
  });
});

describe('IssueDetail save baseline', () => {
  it('refreshes a form that was edited during the save and ends on the saved values', async () => {
    let source = issue(7n, 'Seven', { body: 'Old body' });
    let finishSave!: () => void;
    const pending = new Promise<void>((resolve) => (finishSave = resolve));
    const updateIssue = vi.fn(async (request: board.UpdateIssueRequest) => {
      await pending;
      const saved = issue(7n, request.patch!.title!, { body: 'Old body', revision: 4n });
      // Someone else changes the description before the refetch reads the issue.
      source = issue(7n, saved.title, { body: 'Body from elsewhere', revision: 5n });
      return saved;
    });
    renderWithClient(<IssueDetail {...props} />, client({ getIssue: async () => source, updateIssue }));
    const title = await screen.findByLabelText('Title');
    const save = screen.getByRole('button', { name: 'Save issue' });
    await userEvent.type(title, ' saved');
    await userEvent.click(save);
    await waitFor(() => expect(save).toBeDisabled());
    await userEvent.type(title, '!{Backspace}');
    finishSave();
    await waitFor(() => expect(screen.getByLabelText('Description')).toHaveValue('Body from elsewhere'));
    expect(title).toHaveValue('Seven saved');
  });
});

describe('IssueDetail worker', () => {
  it('shows manual planning and offers the queue when no task is linked', async () => {
    let linked = false;
    const enqueueIssue = vi.fn(async () => {
      linked = true;
      return create(board.WriteResponseSchema, {});
    });
    renderWithClient(
      <IssueDetail {...props} />,
      client({ enqueueIssue, getThread: async () => thread(linked ? 'queued' : undefined) }),
    );
    expect(await screen.findByLabelText('Worker state')).toHaveTextContent('Available for manual planning');
    await userEvent.click(screen.getByRole('button', { name: 'Add to worker queue' }));
    await waitFor(() => expect(screen.getByLabelText('Worker state')).toHaveTextContent('queued'));
    expect(screen.queryByRole('button', { name: 'Add to worker queue' })).not.toBeInTheDocument();
  });

  it('shows the linked task state and hides the queue', async () => {
    renderWithClient(<IssueDetail {...props} />, client({ getThread: async () => thread('running') }));
    expect(await screen.findByLabelText('Worker state')).toHaveTextContent('running');
    expect(screen.queryByRole('button', { name: 'Add to worker queue' })).not.toBeInTheDocument();
  });
});
