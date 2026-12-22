import { create } from '@bufbuild/protobuf';
import { Code, ConnectError } from '@connectrpc/connect';
import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { board } from '@trogonai/proto';
import { describe, expect, it, vi } from 'vitest';

import { IssueDetail } from './issue-detail';
import { issue, renderWithClient, workflow, type FakeClient } from './test-support';

const hier = (boardId: string, issueId: string, number: bigint, title: string, closed = false) =>
  create(board.HierarchyIssueSchema, { boardId, issueId, number, title, closed });

function client(
  overrides: FakeClient = {},
  source = issue(7n, 'Seven', { body: '**hello** <b>raw</b>', channel: 'general' }),
): FakeClient {
  return {
    getIssue: vi.fn(async () => source),
    getBoardWorkflow: vi.fn(async () => workflow()),
    getIssueRelationships: vi.fn(async () => create(board.IssueRelationshipsSchema, {})),
    getThread: vi.fn(async () =>
      create(board.ThreadSchema, {
        messages: [
          { id: 'm0', author: 'a', content: { markdown: 'body' } },
          { id: 'm1', author: 'ada', content: { markdown: 'first *comment*' } },
        ],
      }),
    ),
    explainAccess: vi.fn(async () => create(board.AccessDecisionSchema, { permissions: [] })),
    listIssueSuggestions: vi.fn(async () => create(board.IssueSuggestionPageSchema, {})),
    listTenantIssueDefinitions: vi.fn(async () => create(board.TenantIssueDefinitionsSchema, {})),
    listIssueMetadata: vi.fn(async () => create(board.IssueMetadataListSchema, {})),
    ...overrides,
  };
}

const props = { boardId: 'brd', issueId: 'iss-7', onOpenIssue: vi.fn(), onBack: vi.fn() };

describe('IssueDetail', () => {
  it('renders the description safely, lists comments and posts a reply', async () => {
    const writeMessage = vi.fn(async () => create(board.WriteResponseSchema, {}));
    const fake = client({ writeMessage });
    renderWithClient(<IssueDetail {...props} />, fake);
    expect(await screen.findByRole('heading', { name: 'Seven' })).toBeInTheDocument();
    expect(document.querySelector('b')).toBeNull();
    expect(await screen.findByText('comment')).toBeInTheDocument();
    expect(fake.getThread).toHaveBeenCalledWith(expect.objectContaining({ threadId: 'thr-7' }), expect.anything());
    await userEvent.type(screen.getByLabelText('Comment'), 'thanks');
    await userEvent.click(screen.getByRole('button', { name: 'Post comment' }));
    await waitFor(() => expect(writeMessage).toHaveBeenCalled());
    const request = (writeMessage.mock.calls[0] as unknown[])[0] as board.WriteMessageRequest;
    expect(request.threadId).toBe('thr-7');
    expect(request.action.case).toBe('reply');
  });

  it('highlights and scrolls to the comment named by the link', async () => {
    const scrollIntoView = vi.fn();
    Element.prototype.scrollIntoView = scrollIntoView;
    renderWithClient(<IssueDetail {...props} commentId="m1" />, client());
    const article = (await screen.findByText('comment')).closest('article');
    expect(article).toHaveAttribute('id', 'comment-m1');
    expect(article).toHaveAttribute('data-highlighted', 'true');
    await waitFor(() => expect(scrollIntoView).toHaveBeenCalled());
  });

  it('links to the related slices with the issue id', async () => {
    const onOpenSlice = vi.fn();
    renderWithClient(<IssueDetail {...props} onOpenSlice={onOpenSlice} />, client());
    await userEvent.click(await screen.findByRole('button', { name: 'GitHub automation' }));
    expect(onOpenSlice).toHaveBeenCalledWith('automation', 'iss-7');
    await userEvent.click(screen.getByRole('button', { name: 'Artifacts' }));
    expect(onOpenSlice).toHaveBeenCalledWith('artifacts', 'iss-7');
  });

  it('saves edits as a patch against the loaded revision', async () => {
    const updateIssue = vi.fn(async () => issue(7n, 'Renamed'));
    renderWithClient(<IssueDetail {...props} />, client({ updateIssue }));
    const title = await screen.findByLabelText('Title');
    await userEvent.clear(title);
    await userEvent.type(title, 'Renamed');
    await userEvent.type(screen.getByLabelText('Labels'), 'bug, ui');
    await userEvent.click(screen.getByRole('button', { name: 'Save issue' }));
    await waitFor(() => expect(updateIssue).toHaveBeenCalled());
    const request = (updateIssue.mock.calls[0] as unknown[])[0] as board.UpdateIssueRequest;
    expect(request.ifRevision).toBe(3n);
    expect(request.patch?.title).toBe('Renamed');
    expect(request.patch?.labels?.values).toEqual(['bug', 'ui']);
  });

  it('offers deletion only to a manager and shows a failure in the dialog', async () => {
    const { unmount } = renderWithClient(<IssueDetail {...props} />, client());
    await screen.findByRole('heading', { name: 'Seven' });
    await waitFor(() => expect(screen.queryByRole('button', { name: 'Delete issue' })).not.toBeInTheDocument());
    unmount();

    const deleteIssue = vi
      .fn()
      .mockRejectedValueOnce(new ConnectError('stale revision', Code.Aborted))
      .mockResolvedValue(create(board.IssueDeletionSchema, {}));
    const onBack = vi.fn();
    renderWithClient(
      <IssueDetail {...props} onBack={onBack} />,
      client({
        deleteIssue,
        explainAccess: vi.fn(async () =>
          create(board.AccessDecisionSchema, { permissions: [board.Permission.MANAGE] }),
        ),
      }),
    );
    await userEvent.click(await screen.findByRole('button', { name: 'Delete issue' }));
    await userEvent.click(await screen.findByRole('button', { name: 'Confirm deletion' }));
    expect(await within(await screen.findByRole('alertdialog')).findByRole('alert')).toHaveTextContent(
      'stale revision',
    );
    await userEvent.click(screen.getByRole('button', { name: 'Confirm deletion' }));
    await waitFor(() => expect(onBack).toHaveBeenCalled());
    expect((deleteIssue.mock.calls[1] as unknown[])[0]).toMatchObject({ issueId: 'iss-7', ifRevision: 3n });
  });

  it('walks the hierarchy: hides closed children and lazily expands one', async () => {
    const root = create(board.IssueRelationshipsSchema, {
      parentIssueId: 'p',
      children: ['c1', 'c2'],
      progress: { total: 2, completed: 1 },
      hierarchyIssues: {
        p: hier('brd', 'p', 1n, 'Epic'),
        c1: hier('other', 'c1', 8n, 'Open child'),
        c2: hier('brd', 'c2', 9n, 'Done child', true),
      },
    });
    const nested = create(board.IssueRelationshipsSchema, {
      children: ['g'],
      hierarchyIssues: { g: hier('other', 'g', 10n, 'Grandchild') },
    });
    const getIssueRelationships = vi.fn(async (request: { issueId: string }) =>
      request.issueId === 'c1' ? nested : root,
    );
    const onOpenIssue = vi.fn();
    renderWithClient(<IssueDetail {...props} onOpenIssue={onOpenIssue} />, client({ getIssueRelationships }));
    expect(await screen.findByText('1 of 2 complete')).toBeInTheDocument();
    expect(screen.getByText(/Done child/)).toBeInTheDocument();
    await userEvent.click(screen.getByLabelText('Hide closed sub-issues'));
    expect(screen.queryByText(/Done child/)).not.toBeInTheDocument();
    expect(getIssueRelationships).toHaveBeenCalledTimes(1);
    await userEvent.click(screen.getByRole('button', { name: 'Expand #8' }));
    await userEvent.click(await screen.findByRole('button', { name: /Grandchild/ }));
    expect(onOpenIssue).toHaveBeenCalledWith('other', 'g');
    await userEvent.click(screen.getByRole('button', { name: /Epic/ }));
    expect(onOpenIssue).toHaveBeenCalledWith('brd', 'p');
  });

  it('approves and dismisses suggestions', async () => {
    const pending = (id: string, label: string) =>
      create(board.IssueSuggestionSchema, {
        id,
        issueId: 'iss-7',
        state: 'pending',
        action: { change: { case: 'addLabel', value: label } },
      });
    const approveIssueSuggestion = vi.fn(async () => pending('a', 'x'));
    const dismissIssueSuggestion = vi.fn(async () => pending('b', 'y'));
    renderWithClient(
      <IssueDetail {...props} />,
      client({
        listIssueSuggestions: vi.fn(async () =>
          create(board.IssueSuggestionPageSchema, { suggestions: [pending('a', 'alpha'), pending('b', 'beta')] }),
        ),
        approveIssueSuggestion,
        dismissIssueSuggestion,
      }),
    );
    expect(await screen.findByText('Add label alpha')).toBeInTheDocument();
    await userEvent.click(screen.getAllByRole('button', { name: 'Approve' })[0]!);
    await userEvent.click(screen.getAllByRole('button', { name: 'Dismiss' })[1]!);
    await waitFor(() => expect(approveIssueSuggestion).toHaveBeenCalled());
    await waitFor(() => expect(dismissIssueSuggestion).toHaveBeenCalled());
    expect((approveIssueSuggestion.mock.calls[0] as unknown[])[0]).toMatchObject({ id: 'a', issueId: 'iss-7' });
    expect((dismissIssueSuggestion.mock.calls[0] as unknown[])[0]).toMatchObject({ id: 'b' });
  });

  it('transfers an open issue with a stable key and opens the destination', async () => {
    const transferIssue = vi.fn(async () =>
      create(board.IssueTransferSchema, { destination: { boardId: 'dst', issueId: 'new-1', number: 1n } }),
    );
    const onOpenIssue = vi.fn();
    renderWithClient(<IssueDetail {...props} onOpenIssue={onOpenIssue} />, client({ transferIssue }));
    await userEvent.type(
      await screen.findByLabelText('Destination board', { selector: '#transfer-destination' }),
      'dst',
    );
    await userEvent.click(screen.getByRole('button', { name: 'Transfer issue' }));
    await waitFor(() => expect(onOpenIssue).toHaveBeenCalledWith('dst', 'new-1'));
    expect((transferIssue.mock.calls[0] as unknown[])[0]).toMatchObject({ destinationBoardId: 'dst', ifRevision: 3n });
  });

  it('hides clone and transfer for a closed issue', async () => {
    renderWithClient(<IssueDetail {...props} />, client({}, issue(7n, 'Seven', { state: board.IssueState.CLOSED })));
    await screen.findByRole('heading', { name: 'Seven' });
    expect(screen.queryByRole('button', { name: 'Transfer issue' })).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Prepare clone' })).not.toBeInTheDocument();
  });

  it('prepares a clone draft and creates it against the source revision', async () => {
    const prepareIssueClone = vi.fn(async () =>
      create(board.CloneIssueRequestSchema, {
        boardId: 'brd',
        issueId: 'iss-7',
        sourceRevision: 3n,
        draft: { boardId: 'brd', title: 'Copy of Seven', channel: 'general' },
      }),
    );
    const cloneIssue = vi.fn(async () => issue(11n, 'Copy of Seven', { id: 'iss-11' }));
    const onOpenIssue = vi.fn();
    renderWithClient(<IssueDetail {...props} onOpenIssue={onOpenIssue} />, client({ prepareIssueClone, cloneIssue }));
    await userEvent.click(await screen.findByRole('button', { name: 'Prepare clone' }));
    const form = await screen.findByRole('form', { name: 'Issue draft' });
    expect(within(form).getByLabelText('Title')).toHaveValue('Copy of Seven');
    await userEvent.click(within(form).getByRole('button', { name: 'Create clone' }));
    await waitFor(() => expect(cloneIssue).toHaveBeenCalled());
    const request = (cloneIssue.mock.calls[0] as unknown[])[0] as board.CloneIssueRequest;
    expect(request.sourceRevision).toBe(3n);
    expect(request.draft?.idempotencyKey).toBeTruthy();
    await waitFor(() => expect(onOpenIssue).toHaveBeenCalledWith('brd', 'iss-11'));
  });

  it('queues the issue for a worker with a stable key', async () => {
    const enqueueIssue = vi.fn(async () => create(board.WriteResponseSchema, {}));
    renderWithClient(<IssueDetail {...props} />, client({ enqueueIssue }));
    await userEvent.click(await screen.findByRole('button', { name: 'Add to worker queue' }));
    await waitFor(() => expect(enqueueIssue).toHaveBeenCalled());
    expect((enqueueIssue.mock.calls[0] as unknown[])[0]).toMatchObject({ idempotencyKey: 'enqueue-web-iss-7' });
  });
});
