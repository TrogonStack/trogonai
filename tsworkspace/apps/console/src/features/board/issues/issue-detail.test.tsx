import { create } from '@bufbuild/protobuf';
import { Code, ConnectError } from '@connectrpc/connect';
import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { board } from '@trogonai/proto';
import { describe, expect, it, vi } from 'vitest';

import { IssueDetail } from './issue-detail';
import { defId, optId, definitions, issue, renderWithClient, workflow, type FakeClient } from './test-support';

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
    renderWithClient(
      <IssueDetail {...props} />,
      client({ updateIssue }, issue(7n, 'Seven', { milestone: 'Winter', body: 'Old' })),
    );
    const title = await screen.findByLabelText('Title');
    await userEvent.clear(title);
    await userEvent.type(title, 'Renamed');
    await userEvent.clear(screen.getByLabelText('Description'));
    await userEvent.type(screen.getByLabelText('Description'), 'New body');
    await userEvent.type(screen.getByLabelText('Assignees'), 'ada, bob');
    await userEvent.clear(screen.getByLabelText('Milestone'));
    await userEvent.type(screen.getByLabelText('Labels'), 'bug, ui');
    await userEvent.click(screen.getByRole('button', { name: 'Save issue' }));
    await waitFor(() => expect(updateIssue).toHaveBeenCalled());
    const request = (updateIssue.mock.calls[0] as unknown[])[0] as board.UpdateIssueRequest;
    expect(request.ifRevision).toBe(3n);
    expect(request.patch?.title).toBe('Renamed');
    expect(request.patch?.body).toBe('New body');
    expect(request.patch?.assignees?.values).toEqual(['ada', 'bob']);
    expect(request.patch?.milestoneChange.case).toBe('clearMilestone');
    expect(request.patch?.labels?.values).toEqual(['bug', 'ui']);
  });

  it('keeps unsaved edits across a status change and saves them on the new revision', async () => {
    let current = issue(7n, 'Seven', { body: 'Old body' });
    const getIssue = vi.fn(async () => current);
    const updateIssue = vi.fn(async (request: board.UpdateIssueRequest) => {
      current = issue(7n, request.patch?.title || current.title, {
        body: request.patch?.body ?? current.body,
        revision: current.revision + 1n,
        workflowStepId: request.patch?.workflowStepId || current.workflowStepId,
      });
      return current;
    });
    renderWithClient(<IssueDetail {...props} />, client({ getIssue, updateIssue }));
    const title = await screen.findByLabelText('Title');
    await userEvent.clear(title);
    await userEvent.type(title, 'Draft title');
    await userEvent.selectOptions(screen.getByLabelText('Status'), 'In progress');
    await waitFor(() => expect(getIssue.mock.calls.length).toBeGreaterThan(1));
    await waitFor(() => expect(screen.getByLabelText('Status')).toHaveValue('s-progress'));
    expect(screen.getByLabelText('Title')).toHaveValue('Draft title');
    await userEvent.click(screen.getByRole('button', { name: 'Save issue' }));
    await waitFor(() => expect(updateIssue).toHaveBeenCalledTimes(2));
    const save = (updateIssue.mock.calls[1] as unknown[])[0] as board.UpdateIssueRequest;
    expect(save.ifRevision).toBe(4n);
    expect(save.patch?.title).toBe('Draft title');
  });

  it('keeps canonical saved values and revision through a stale refetch and a failed second save', async () => {
    const saved = issue(7n, 'Renamed', { revision: 4n });
    const updateIssue = vi
      .fn(async (_request: board.UpdateIssueRequest) => saved)
      .mockResolvedValueOnce(saved)
      .mockRejectedValueOnce(new ConnectError('Save unavailable', Code.Unavailable));
    renderWithClient(<IssueDetail {...props} />, client({ updateIssue }, issue(7n, 'Seven', { milestone: 'Winter' })));
    const title = await screen.findByLabelText('Title');
    const milestone = screen.getByLabelText('Milestone');
    const save = screen.getByRole('button', { name: 'Save issue' });
    await userEvent.clear(title);
    await userEvent.type(title, ' Renamed ');
    await userEvent.clear(milestone);
    await userEvent.click(save);
    await screen.findByText('Issue saved.');
    await waitFor(() => expect(title).toHaveValue('Renamed'));
    expect(milestone).toHaveValue('');
    await userEvent.type(screen.getByLabelText('Description'), 'Draft');
    await userEvent.click(save);
    await screen.findByText(/Save unavailable/);
    expect(title).toHaveValue('Renamed');
    expect(milestone).toHaveValue('');
    await userEvent.click(save);
    await waitFor(() => expect(updateIssue).toHaveBeenCalledTimes(3));
    for (const [request] of updateIssue.mock.calls.slice(1)) {
      expect(request).toMatchObject({
        ifRevision: 4n,
        patch: { title: 'Renamed', body: 'Draft', milestoneChange: { case: 'clearMilestone' } },
      });
    }
  });

  it('keeps edits made while saving and submits them against the saved revision', async () => {
    let current = issue(7n, 'Seven', { body: 'Original' });
    let finishSave!: () => void;
    const pending = new Promise<void>((resolve) => {
      finishSave = resolve;
    });
    const updateIssue = vi.fn(async (request: board.UpdateIssueRequest) => {
      await pending;
      const saved = issue(7n, request.patch?.title || current.title, {
        body: request.patch?.body,
        revision: current.revision + 1n,
      });
      current = issue(7n, saved.title, { body: 'Changed on the server', revision: saved.revision + 1n });
      return saved;
    });
    renderWithClient(<IssueDetail {...props} />, client({ getIssue: async () => current, updateIssue }));
    const title = await screen.findByLabelText('Title');
    const save = screen.getByRole('button', { name: 'Save issue' });
    await userEvent.type(title, ' saved');
    await userEvent.click(save);
    await waitFor(() => expect(save).toBeDisabled());
    await userEvent.type(title, ' draft');
    finishSave();
    await waitFor(() => expect(save).toBeEnabled());
    await waitFor(() => expect(screen.getByLabelText('Description')).toHaveValue('Changed on the server'));
    expect(title).toHaveValue('Seven saved draft');
    expect(screen.queryByText('Issue saved.')).not.toBeInTheDocument();
    await userEvent.click(save);
    await waitFor(() => expect(updateIssue).toHaveBeenCalledTimes(2));
    expect(updateIssue.mock.calls[1][0]).toMatchObject({
      ifRevision: 5n,
      patch: { title: 'Seven saved draft', body: 'Changed on the server' },
    });
    expect(await screen.findByText('Issue saved.')).toBeInTheDocument();
  });

  it('refreshes untouched custom fields while retaining individual changes and clears across revisions', async () => {
    const text = (value: string) => create(board.IssueFieldSchema, { value: { case: 'text', value } });
    const entries = ['Size', 'Area', 'Owner'].map((name) =>
      create(board.IssueMetadataSchema, { id: name, name, definition: { case: 'textField', value: {} } }),
    );
    let current = issue(7n, 'Seven', { fields: { Size: text('S'), Area: text('UI'), Owner: text('Ada') } });
    const updateIssue = vi.fn(async () => {
      current = issue(7n, 'Seven', {
        revision: 4n,
        workflowStepId: 's-progress',
        fields: { Size: text('S'), Area: text('API'), Owner: text('Ada') },
      });
      return current;
    });
    renderWithClient(
      <IssueDetail {...props} />,
      client({ getIssue: async () => current, updateIssue, listIssueMetadata: async () => ({ entries }) }),
    );
    await userEvent.type(await screen.findByLabelText('Size'), 'mall');
    await userEvent.clear(screen.getByLabelText('Owner'));
    await userEvent.selectOptions(screen.getByLabelText('Status'), 'In progress');
    await waitFor(() => expect(screen.getByLabelText('Area')).toHaveValue('API'));
    expect(screen.getByLabelText('Size')).toHaveValue('Small');
    expect(screen.getByLabelText('Owner')).toHaveValue('');
    await userEvent.click(screen.getByRole('button', { name: 'Save issue' }));
    await waitFor(() => expect(updateIssue).toHaveBeenCalledTimes(2));
    const save = (updateIssue.mock.calls[1] as unknown[])[0] as board.UpdateIssueRequest;
    expect(save.patch?.fields).toEqual({ Size: text('Small') });
    expect(save.patch?.clearFields).toEqual(['Owner']);
  });

  it('reads and writes board field values under the field name, as the server keys them', async () => {
    const updateIssue = vi.fn(async () => issue(7n, 'Seven'));
    const size = create(board.IssueMetadataSchema, {
      id: 'field-1',
      name: 'Size',
      definition: { case: 'textField', value: {} },
    });
    renderWithClient(
      <IssueDetail {...props} />,
      client(
        {
          updateIssue,
          listIssueMetadata: vi.fn(async () => create(board.IssueMetadataListSchema, { entries: [size] })),
        },
        issue(7n, 'Seven', { fields: { Size: { value: { case: 'text', value: 'small' } } } }),
      ),
    );
    const field = await screen.findByLabelText('Size');
    expect(field).toHaveValue('small');
    await userEvent.clear(field);
    await userEvent.type(field, 'large');
    await userEvent.click(screen.getByRole('button', { name: 'Save issue' }));
    await waitFor(() => expect(updateIssue).toHaveBeenCalled());
    const request = (updateIssue.mock.calls[0] as unknown[])[0] as board.UpdateIssueRequest;
    expect(Object.keys(request.patch?.fields ?? {})).toEqual(['Size']);
    expect(request.patch?.fields?.Size?.value).toEqual({ case: 'text', value: 'large' });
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
      childIssueIds: ['c1', 'c2'],
      progress: { total: 2, completed: 1 },
      hierarchyIssues: {
        p: hier('brd', 'p', 1n, 'Epic'),
        c1: hier('other', 'c1', 8n, 'Open child'),
        c2: hier('brd', 'c2', 9n, 'Done child', true),
      },
    });
    const nested = create(board.IssueRelationshipsSchema, {
      childIssueIds: ['g'],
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
    await userEvent.click(await screen.findByRole('link', { name: /Grandchild/ }));
    expect(onOpenIssue).toHaveBeenCalledWith('other', 'g');
    await userEvent.click(screen.getByRole('link', { name: /Epic/ }));
    expect(onOpenIssue).toHaveBeenCalledWith('brd', 'p');
  });

  it('exposes parent and child permalinks and leaves modified clicks to the browser', async () => {
    const relationships = create(board.IssueRelationshipsSchema, {
      parentIssueId: 'p',
      childIssueIds: ['c1'],
      hierarchyIssues: { p: hier('brd', 'p', 1n, 'Release train'), c1: hier('other board', 'c1', 8n, 'Check route') },
    });
    const onOpenIssue = vi.fn();
    renderWithClient(
      <IssueDetail {...props} onOpenIssue={onOpenIssue} />,
      client({ getIssueRelationships: async () => relationships }),
    );
    const parent = await screen.findByRole('link', { name: /Release train/ });
    const child = screen.getByRole('link', { name: /Check route/ });
    expect(parent).toHaveAttribute('href', '/boards/brd/issues/p');
    expect(child).toHaveAttribute('href', '/boards/other%20board/issues/c1');
    for (const modifier of ['{Control>}', '{Meta>}', '{Shift>}', '{Alt>}']) {
      const user = userEvent.setup();
      await user.keyboard(modifier);
      await user.click(child);
      await user.keyboard('{/Control}{/Meta}{/Shift}{/Alt}');
    }
    expect(onOpenIssue).not.toHaveBeenCalled();
    await userEvent.click(child);
    expect(onOpenIssue).toHaveBeenCalledWith('other board', 'c1');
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
    expect(await screen.findByText('Add label · alpha')).toBeInTheDocument();
    await userEvent.click(screen.getAllByRole('button', { name: 'Approve' })[0]!);
    await userEvent.click(screen.getAllByRole('button', { name: 'Dismiss' })[1]!);
    await waitFor(() => expect(approveIssueSuggestion).toHaveBeenCalled());
    await waitFor(() => expect(dismissIssueSuggestion).toHaveBeenCalled());
    expect((approveIssueSuggestion.mock.calls[0] as unknown[])[0]).toMatchObject({ id: 'a', issueId: 'iss-7' });
    expect((dismissIssueSuggestion.mock.calls[0] as unknown[])[0]).toMatchObject({ id: 'b' });
  });

  it('shows who proposed and reviewed each suggestion, and says when there are none', async () => {
    const reviewed = create(board.IssueSuggestionSchema, {
      id: 's1',
      issueId: 'iss-7',
      state: 'approved',
      actorId: 'ada',
      confidence: 'HIGH',
      rationale: 'Release triage',
      resolvedBy: 'lin',
      action: {
        change: {
          case: 'addField',
          value: { name: 'Areas', value: { value: { case: 'multiSelect', value: { values: ['api', 'ui'] } } } },
        },
      },
    });
    const listIssueSuggestions = vi.fn(async () =>
      create(board.IssueSuggestionPageSchema, { suggestions: [reviewed] }),
    );
    renderWithClient(<IssueDetail {...props} />, client({ listIssueSuggestions }));
    const section = await screen.findByRole('region', { name: 'Suggestions' });
    expect(await within(section).findByText('Set field · Areas = api, ui')).toBeInTheDocument();
    expect(within(section).getByText('ada · approved · HIGH')).toBeInTheDocument();
    expect(within(section).getByText('Release triage')).toBeInTheDocument();
    expect(within(section).getByText('Reviewed by lin')).toBeInTheDocument();
    expect(within(section).queryByRole('button', { name: 'Approve' })).not.toBeInTheDocument();
  });

  it('says when an issue has no suggestions', async () => {
    renderWithClient(<IssueDetail {...props} />, client());
    const section = await screen.findByRole('region', { name: 'Suggestions' });
    expect(await within(section).findByText('No suggestions yet.')).toBeInTheDocument();
  });

  it('proposes a typed field value with a confidence, and a close with the default reason', async () => {
    const proposeIssueSuggestion = vi.fn(async () => create(board.IssueSuggestionSchema, {}));
    renderWithClient(<IssueDetail {...props} />, client({ proposeIssueSuggestion }));
    const form = await screen.findByRole('form', { name: 'Propose suggestion' });
    await userEvent.selectOptions(within(form).getByLabelText('Suggested change'), 'addField');
    await userEvent.type(within(form).getByLabelText('Field name'), 'Size');
    await userEvent.selectOptions(within(form).getByLabelText('Field type'), 'number');
    await userEvent.type(within(form).getByLabelText('Field value'), '3.5');
    await userEvent.type(within(form).getByLabelText('Rationale'), 'Estimated');
    await userEvent.selectOptions(within(form).getByLabelText('Confidence'), 'HIGH');
    await userEvent.click(within(form).getByRole('button', { name: 'Propose suggestion' }));
    await waitFor(() => expect(proposeIssueSuggestion).toHaveBeenCalledTimes(1));
    const first = (proposeIssueSuggestion.mock.calls[0] as unknown[])[0] as board.ProposeIssueSuggestionRequest;
    expect(first.action?.change).toEqual({
      case: 'addField',
      value: expect.objectContaining({
        name: 'Size',
        value: expect.objectContaining({ value: { case: 'number', value: 3.5 } }),
      }),
    });
    expect(first).toMatchObject({ rationale: 'Estimated', confidence: 'HIGH' });
    await waitFor(() => expect(within(form).getByLabelText('Field name')).toHaveValue(''));

    await userEvent.selectOptions(within(form).getByLabelText('Suggested change'), 'closeIssue');
    await userEvent.click(within(form).getByRole('button', { name: 'Propose suggestion' }));
    await waitFor(() => expect(proposeIssueSuggestion).toHaveBeenCalledTimes(2));
    const close = (proposeIssueSuggestion.mock.calls[1] as unknown[])[0] as board.ProposeIssueSuggestionRequest;
    expect(close.action?.change).toEqual({ case: 'closeIssue', value: 'completed' });
    expect(close.confidence).toBeUndefined();
    await userEvent.click(within(form).getByRole('button', { name: 'Propose suggestion' }));
    await waitFor(() => expect(proposeIssueSuggestion).toHaveBeenCalledTimes(3));
    const again = (proposeIssueSuggestion.mock.calls[2] as unknown[])[0] as board.ProposeIssueSuggestionRequest;
    expect(again.idempotencyKey).not.toBe(close.idempotencyKey);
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

  it('prepares a clone for the destination channel and drops the proposal when the destination changes', async () => {
    const prepareIssueClone = vi.fn(async () =>
      create(board.CloneIssueRequestSchema, {
        boardId: 'brd',
        issueId: 'iss-7',
        sourceRevision: 3n,
        draft: { boardId: 'other', title: 'Copy of Seven', channel: 'ops' },
      }),
    );
    renderWithClient(<IssueDetail {...props} />, client({ prepareIssueClone }));
    expect(await screen.findByLabelText('Destination channel')).toHaveValue('general');
    await userEvent.clear(screen.getByLabelText('Destination channel'));
    await userEvent.type(screen.getByLabelText('Destination channel'), 'ops');
    const clone = screen.getByRole('region', { name: 'Clone issue' });
    await userEvent.clear(within(clone).getByLabelText('Destination board'));
    await userEvent.type(within(clone).getByLabelText('Destination board'), 'other');
    await userEvent.click(screen.getByRole('button', { name: 'Prepare clone' }));
    expect(await screen.findByRole('form', { name: 'Issue draft' })).toBeInTheDocument();
    expect(prepareIssueClone).toHaveBeenCalledWith(
      expect.objectContaining({
        boardId: 'brd',
        issueId: 'iss-7',
        destinationBoardId: 'other',
        destinationChannel: 'ops',
      }),
    );
    await userEvent.type(within(clone).getByLabelText('Destination board'), '2');
    expect(screen.queryByRole('form', { name: 'Issue draft' })).not.toBeInTheDocument();
  });

  it('downloads an attachment and keeps its object URL alive while the browser saves it', async () => {
    let finish: (file: board.IssueFormUpload) => void = () => {};
    const getIssueAttachment = vi.fn(() => new Promise<board.IssueFormUpload>((resolve) => (finish = resolve)));
    const createObjectURL = vi.fn(() => 'blob:file');
    const revokeObjectURL = vi.fn();
    const click = vi.spyOn(HTMLAnchorElement.prototype, 'click').mockImplementation(() => {});
    Object.assign(URL, { createObjectURL, revokeObjectURL });
    const attached = issue(7n, 'Seven', {
      attachments: [create(board.IssueAttachmentSchema, { number: 2, name: 'trace.log' })],
    });
    renderWithClient(<IssueDetail {...props} />, client({ getIssueAttachment }, attached));
    const button = await screen.findByRole('button', { name: 'Download trace.log' });
    await userEvent.click(button);
    expect(getIssueAttachment).toHaveBeenCalledWith(expect.objectContaining({ issueId: 'iss-7', number: 2 }));
    expect(button).toBeDisabled();
    finish(create(board.IssueFormUploadSchema, { name: 'trace.log', content: new Uint8Array([1]) }));
    await waitFor(() => expect(click).toHaveBeenCalled());
    expect(createObjectURL).toHaveBeenCalled();
    expect(revokeObjectURL).not.toHaveBeenCalled();
    await waitFor(() => expect(button).toBeEnabled());
    click.mockRestore();
  });

  it('queues the issue for a worker with a stable key', async () => {
    const enqueueIssue = vi.fn(async () => create(board.WriteResponseSchema, {}));
    renderWithClient(<IssueDetail {...props} />, client({ enqueueIssue }));
    await userEvent.click(await screen.findByRole('button', { name: 'Add to worker queue' }));
    await waitFor(() => expect(enqueueIssue).toHaveBeenCalled());
    expect((enqueueIssue.mock.calls[0] as unknown[])[0]).toMatchObject({ idempotencyKey: 'enqueue-web-iss-7' });
  });
});

it('reuses a concurrently created milestone and keeps existing labels when a new label is denied', async () => {
  const milestone = create(board.IssueMetadataSchema, { name: 'Winter', definition: { case: 'milestone', value: {} } });
  const entries: board.IssueMetadata[] = [];
  const saveIssueMetadata = vi.fn(async ({ entry }: board.SaveIssueMetadataRequest) => {
    if (entry?.definition.case === 'milestone') {
      entries.push(milestone);
      throw new ConnectError('Already created', Code.AlreadyExists);
    }
    if (entry?.name === 'denied') throw new ConnectError('Forbidden', Code.PermissionDenied);
    return entry;
  });
  const updateIssue = vi.fn();
  renderWithClient(
    <IssueDetail {...props} />,
    client(
      { listIssueMetadata: async () => ({ entries: [...entries] }), saveIssueMetadata, updateIssue },
      issue(7n, 'Seven', { labels: ['bug'] }),
    ),
  );
  for (const toggle of await screen.findAllByText('Choose or create labels and milestones'))
    await userEvent.click(toggle);
  await userEvent.type(screen.getByLabelText('New milestone name'), 'winter');
  await userEvent.click(screen.getByText('Create milestone'));
  await waitFor(() => expect(screen.getByLabelText('Milestone')).toHaveValue('Winter'));
  await userEvent.clear(screen.getByLabelText('Milestone'));
  await userEvent.selectOptions(screen.getByLabelText('Existing milestone'), 'Winter');
  await userEvent.type(screen.getByLabelText('New label name'), 'denied');
  await userEvent.click(screen.getByText('Create label'));
  expect(await screen.findByText('You cannot create a label here.')).toBeVisible();
  expect(screen.getByLabelText('Labels')).toHaveValue('bug');
  await userEvent.clear(screen.getByLabelText('New label name'));
  await userEvent.type(screen.getByLabelText('New label name'), 'docs');
  await userEvent.click(screen.getByText('Create label'));
  await waitFor(() => expect(screen.getByLabelText('Labels')).toHaveValue('bug, docs'));
  await userEvent.click(screen.getByText('Save issue'));
  await waitFor(() => expect(updateIssue).toHaveBeenCalled());
  expect(updateIssue.mock.calls[0]![0].patch).toMatchObject({
    labels: { values: ['bug', 'docs'] },
    milestoneChange: { case: 'milestone', value: 'Winter' },
  });
});

it('clears a saved multi-select without erasing untouched fields', async () => {
  const updateIssue = vi.fn();
  const source = issue(7n, 'Seven', {
    tenantTypeId: defId.defect,
    tenantFields: {
      [defId.platforms]: { value: { case: 'multiSelect', value: { values: [optId.linux, optId.mac] } } },
      [defId.urgency]: { value: { case: 'singleSelect', value: optId.urgent } },
    },
  });
  renderWithClient(
    <IssueDetail {...props} />,
    client({ updateIssue, listTenantIssueDefinitions: async () => definitions() }, source),
  );
  expect(await screen.findByLabelText('Linux')).toBeChecked();
  expect(screen.getByLabelText('macOS')).toBeChecked();
  await userEvent.click(screen.getByText('Clear Platforms'));
  expect(screen.getByLabelText('macOS')).not.toBeChecked();
  await userEvent.click(screen.getByText('Save issue'));
  await waitFor(() => expect(updateIssue).toHaveBeenCalled());
  expect(updateIssue.mock.calls[0]![0].patch.clearTenantFields).toEqual([defId.platforms]);
  expect(updateIssue.mock.calls[0]![0].patch.tenantFields).toEqual({});
});

it('cancels deletion and removes the action when manager access is revoked', async () => {
  let allowed = true;
  const deleteIssue = vi.fn(async () => {
    allowed = false;
    throw new ConnectError('Unavailable', Code.NotFound);
  });
  renderWithClient(
    <IssueDetail {...props} />,
    client({ deleteIssue, explainAccess: async () => ({ permissions: allowed ? [board.Permission.MANAGE] : [] }) }),
  );
  await userEvent.click(await screen.findByText('Delete issue'));
  await userEvent.click(await screen.findByText('Cancel'));
  expect(deleteIssue).not.toHaveBeenCalled();
  await userEvent.click(await screen.findByText('Delete issue'));
  await userEvent.click(await screen.findByText('Confirm deletion'));
  await waitFor(() => expect(screen.queryByText('Delete issue')).not.toBeInTheDocument());
  expect(deleteIssue).toHaveBeenCalledTimes(1);
  expect(screen.getByRole('heading', { name: 'Seven' })).toBeVisible();
});

it('downloads the issue attachment by number with the original bytes and Unicode filename', async () => {
  const name = 'résumé Ω.html';
  const content = new Uint8Array([0, 255, 129, 60, 33, 127]);
  const getIssueAttachment = vi.fn(async () => ({ name, content }));
  const anchor = vi.spyOn(HTMLAnchorElement.prototype, 'click').mockImplementation(() => {});
  const createObjectURL = vi.fn((_blob: Blob) => 'blob:attachment');
  class DownloadURL extends URL {
    static override createObjectURL = createObjectURL;
    static override revokeObjectURL = vi.fn();
  }
  vi.stubGlobal('URL', DownloadURL);
  try {
    renderWithClient(
      <IssueDetail {...props} />,
      client({ getIssueAttachment }, issue(7n, 'Seven', { attachments: [{ name, number: 4 }] })),
    );
    await userEvent.click(await screen.findByText('Download ' + name));
    await waitFor(() => expect(anchor).toHaveBeenCalledTimes(1));
    expect(getIssueAttachment).toHaveBeenCalledWith({ boardId: 'brd', issueId: 'iss-7', number: 4 });
    expect(anchor.mock.contexts[0]).toMatchObject({ download: name, href: 'blob:attachment' });
    const reader = new FileReader();
    const data = new Promise<ArrayBuffer>((resolve, reject) => {
      reader.onload = () => resolve(reader.result as ArrayBuffer);
      reader.onerror = () => reject(reader.error);
    });
    reader.readAsArrayBuffer(createObjectURL.mock.calls[0]![0]);
    expect(new Uint8Array(await data)).toEqual(content);
  } finally {
    vi.unstubAllGlobals();
    anchor.mockRestore();
  }
});

it('drops a clone draft on close and reopens from the new revision with editable shared fields', async () => {
  let source = issue(7n, 'Seven', {
    tenantTypeId: defId.defect,
    tenantFields: {
      [defId.platforms]: { value: { case: 'multiSelect', value: { values: [optId.linux, optId.mac] } } },
    },
  });
  const updateIssue = async ({ patch }: board.UpdateIssueRequest) => {
    const closed = patch?.workflowStepId === 's-done';
    source = {
      ...source,
      revision: source.revision + 1n,
      workflowStepId: patch!.workflowStepId!,
      state: closed ? board.IssueState.CLOSED : board.IssueState.OPEN,
    };
    return source;
  };
  const prepareIssueClone = async () =>
    create(board.CloneIssueRequestSchema, {
      sourceRevision: source.revision,
      draft: {
        boardId: 'brd',
        title: source.title,
        body: 'Review',
        tenantTypeId: source.tenantTypeId,
        tenantFields: source.tenantFields,
      },
    });
  const cloneIssue = vi.fn(async (_request: board.CloneIssueRequest) => issue(8n, 'Edited clone'));
  renderWithClient(
    <IssueDetail {...props} />,
    client({
      getIssue: async () => source,
      listTenantIssueDefinitions: async () => definitions(),
      updateIssue,
      prepareIssueClone,
      cloneIssue,
    }),
  );
  await userEvent.click(await screen.findByText('Prepare clone'));
  const draft = async () => within(await screen.findByRole('form', { name: 'Issue draft' }));
  await userEvent.type((await draft()).getByLabelText('Title'), ' discarded');
  await userEvent.selectOptions(screen.getByLabelText('Status', { selector: '#issue-status' }), 'Done');
  await waitFor(() => expect(screen.queryByText('Prepare clone')).not.toBeInTheDocument());
  await userEvent.selectOptions(screen.getByLabelText('Status'), 'Todo');
  await userEvent.click(await screen.findByText('Prepare clone'));
  const form = await draft();
  expect(form.getByLabelText('Title')).toHaveValue('Seven');
  expect(form.getByLabelText('Description')).toHaveValue('Review');
  expect(await form.findByLabelText('macOS')).toBeChecked();
  await userEvent.click(form.getByLabelText('Linux'));
  await userEvent.clear(form.getByLabelText('Title'));
  await userEvent.type(form.getByLabelText('Title'), 'Edited clone');
  await userEvent.click(form.getByText('Create clone'));
  await waitFor(() => expect(cloneIssue).toHaveBeenCalled());
  expect(cloneIssue.mock.calls[0]![0]).toMatchObject({
    sourceRevision: 5n,
    draft: {
      title: 'Edited clone',
      tenantFields: { [defId.platforms]: { value: { value: { values: [optId.mac] } } } },
    },
  });
  expect(screen.getByRole('heading', { name: 'Seven' })).toBeVisible();
});

it.each(['Approve', 'Dismiss'])('proposes a label with rationale and refreshes after %s', async (action) => {
  let suggestions: board.IssueSuggestion[] = [];
  let source = issue(7n, 'Seven');
  const proposeIssueSuggestion = vi.fn(async (request: board.ProposeIssueSuggestionRequest) => {
    suggestions = [
      create(board.IssueSuggestionSchema, {
        action: request.action,
        confidence: request.confidence,
        rationale: request.rationale,
        id: 's',
        state: 'pending',
      }),
    ];
    return suggestions[0];
  });
  const review = async (approved: boolean) => {
    if (approved) source = issue(7n, 'Seven', { revision: 4n, labels: ['release'] });
    suggestions = [{ ...suggestions[0]!, state: approved ? 'approved' : 'dismissed' }];
    return suggestions[0];
  };
  renderWithClient(
    <IssueDetail {...props} />,
    client({
      getIssue: async () => source,
      listIssueSuggestions: async () => ({ suggestions }),
      proposeIssueSuggestion,
      approveIssueSuggestion: () => review(true),
      dismissIssueSuggestion: () => review(false),
    }),
  );
  await userEvent.type(await screen.findByLabelText('Label name'), 'release');
  await userEvent.type(screen.getByLabelText('Rationale'), 'Ready');
  await userEvent.selectOptions(screen.getByLabelText('Confidence'), 'HIGH');
  await userEvent.click(screen.getByRole('button', { name: 'Propose suggestion' }));
  expect(await screen.findByText('Add label · release')).toBeVisible();
  expect(screen.getByText('Ready')).toBeVisible();
  await userEvent.click(screen.getByText(action));
  expect(await screen.findByText(action === 'Approve' ? 'approved · HIGH' : 'dismissed · HIGH')).toBeVisible();
  await waitFor(() => expect(screen.getByLabelText('Labels')).toHaveValue(action === 'Approve' ? 'release' : ''));
});

it.each([
  ['setType', 'Defect'],
  ['addAssignee', 'ada'],
  ['closeAsDuplicateOfIssueId', '42'],
  ['closeIssue', 'not_planned'],
  ['addField', 'high'],
] as const)('proposes %s with the selected value', async (kind, value) => {
  const valueLabel = {
    setType: 'Issue type',
    addAssignee: 'Principal ID',
    closeAsDuplicateOfIssueId: 'Canonical issue',
    addField: 'Field value',
  } as const;
  const proposeIssueSuggestion = vi.fn();
  renderWithClient(<IssueDetail {...props} />, client({ proposeIssueSuggestion }));
  await userEvent.selectOptions(await screen.findByLabelText('Suggested change'), kind);
  if (kind === 'addField') await userEvent.type(screen.getByLabelText('Field name'), 'Priority');
  if (kind === 'closeIssue') await userEvent.selectOptions(screen.getByLabelText('Close reason'), value);
  else await userEvent.type(screen.getByLabelText(valueLabel[kind]), value);
  await userEvent.click(screen.getByRole('button', { name: 'Propose suggestion' }));
  await waitFor(() => expect(proposeIssueSuggestion).toHaveBeenCalled());
  expect(proposeIssueSuggestion.mock.calls[0]![0].action.change).toMatchObject({
    case: kind,
    value: kind === 'addField' ? { name: 'Priority', value: { value: { case: 'text', value } } } : value,
  });
});

it.each([
  ['date', '2026-12-31', { case: 'date', value: '2026-12-31' }],
  ['singleSelect', 'high', { case: 'singleSelect', value: 'high' }],
  ['multiSelect', 'linux, mac ,', { case: 'multiSelect', value: { values: ['linux', 'mac'] } }],
] as const)('proposes a typed %s field value', async (type, input, expected) => {
  const proposeIssueSuggestion = vi.fn(async (_request: board.ProposeIssueSuggestionRequest) =>
    create(board.IssueSuggestionSchema, {}),
  );
  renderWithClient(<IssueDetail {...props} />, client({ proposeIssueSuggestion }));
  await userEvent.selectOptions(await screen.findByLabelText('Suggested change'), 'addField');
  await userEvent.type(screen.getByLabelText('Field name'), 'Priority');
  await userEvent.selectOptions(screen.getByLabelText('Field type'), type);
  await userEvent.type(screen.getByLabelText('Field value'), input);
  await userEvent.click(screen.getByRole('button', { name: 'Propose suggestion' }));
  await waitFor(() => expect(proposeIssueSuggestion).toHaveBeenCalled());
  expect(proposeIssueSuggestion.mock.calls[0]![0].action?.change).toMatchObject({
    case: 'addField',
    value: { name: 'Priority', value: { value: expected } },
  });
});

it('blocks a date proposal that does not parse', async () => {
  const proposeIssueSuggestion = vi.fn(async (_request: board.ProposeIssueSuggestionRequest) =>
    create(board.IssueSuggestionSchema, {}),
  );
  renderWithClient(<IssueDetail {...props} />, client({ proposeIssueSuggestion }));
  await userEvent.selectOptions(await screen.findByLabelText('Suggested change'), 'addField');
  await userEvent.type(screen.getByLabelText('Field name'), 'Due');
  await userEvent.selectOptions(screen.getByLabelText('Field type'), 'date');
  await userEvent.type(screen.getByLabelText('Field value'), 'next week');
  expect(screen.getByRole('button', { name: 'Propose suggestion' })).toBeDisabled();
  expect(proposeIssueSuggestion).not.toHaveBeenCalled();
});

it('submits the default close reason without reselecting it after another value was typed', async () => {
  const proposeIssueSuggestion = vi.fn(async (_request: board.ProposeIssueSuggestionRequest) =>
    create(board.IssueSuggestionSchema, {}),
  );
  renderWithClient(<IssueDetail {...props} />, client({ proposeIssueSuggestion }));
  await userEvent.type(await screen.findByLabelText('Label name'), 'release');
  await userEvent.selectOptions(screen.getByLabelText('Suggested change'), 'closeIssue');
  expect(screen.getByLabelText('Close reason')).toHaveValue('completed');
  await userEvent.click(screen.getByRole('button', { name: 'Propose suggestion' }));
  await waitFor(() => expect(proposeIssueSuggestion).toHaveBeenCalled());
  expect(proposeIssueSuggestion.mock.calls[0]![0].action?.change).toEqual({ case: 'closeIssue', value: 'completed' });
});

it('moves between custom steps of the same status and closes as a duplicate at the latest revision', async () => {
  const steps = workflow().steps;
  steps.push(
    create(board.BoardWorkflowStepSchema, {
      id: 'research',
      name: 'Research',
      baseStatus: board.IssueStatus.IN_PROGRESS,
      position: 7,
    }),
  );
  const updateIssue = vi.fn();
  const closeIssue = vi.fn();
  let source = issue(7n, 'Seven', { workflowStepId: 's-progress' });
  updateIssue.mockImplementation(
    async () => (source = issue(7n, 'Seven', { workflowStepId: 'research', revision: 4n })),
  );
  renderWithClient(
    <IssueDetail {...props} />,
    client({ getBoardWorkflow: async () => workflow(steps), getIssue: async () => source, updateIssue, closeIssue }),
  );
  await userEvent.selectOptions(await screen.findByLabelText('Status'), 'Research');
  await waitFor(() => expect(screen.getByLabelText('Status')).toHaveValue('research'));
  expect(updateIssue.mock.calls[0]![0]).toMatchObject({ ifRevision: 3n, patch: { workflowStepId: 'research' } });
  await userEvent.selectOptions(screen.getByLabelText('Status'), 'Duplicate');
  await userEvent.type(await screen.findByLabelText('Canonical issue'), '42');
  await userEvent.click(screen.getByRole('button', { name: 'Mark as duplicate' }));
  await waitFor(() =>
    expect(closeIssue).toHaveBeenCalledWith(
      expect.objectContaining({ duplicateOfIssueId: '42', ifRevision: 4n, workflowStepId: 's-dup' }),
    ),
  );
});

it('edits shared text and numeric fields while preserving selected retired options', async () => {
  const catalog = definitions();
  catalog.entries.push(
    ...create(board.TenantIssueDefinitionsSchema, {
      entries: [
        {
          id: defId.note,
          name: 'Notes',
          definition: { case: 'field', value: { pinUntyped: true, kind: { case: 'text', value: {} } } },
        },
        {
          id: defId.points,
          name: 'Points',
          definition: { case: 'field', value: { pinUntyped: true, kind: { case: 'number', value: {} } } },
        },
        {
          id: defId.area,
          name: 'Area',
          definition: {
            case: 'field',
            value: {
              pinUntyped: true,
              kind: {
                case: 'multiSelect',
                value: {
                  options: [
                    { id: optId.web, name: 'Web', retired: true },
                    { id: optId.ios, name: 'Mobile', retired: true },
                  ],
                },
              },
            },
          },
        },
      ],
    }).entries,
  );
  const updateIssue = vi.fn();
  const source = issue(7n, 'Seven', {
    tenantFields: { [defId.area]: { value: { case: 'multiSelect', value: { values: [optId.web] } } } },
  });
  renderWithClient(
    <IssueDetail {...props} />,
    client({ updateIssue, listTenantIssueDefinitions: async () => catalog }, source),
  );
  expect(await screen.findByLabelText('Web (retired)')).toBeChecked();
  expect(screen.queryByLabelText('Mobile (retired)')).not.toBeInTheDocument();
  await userEvent.type(screen.getByLabelText('Notes'), 'ready');
  await userEvent.type(screen.getByLabelText('Points'), '3');
  await userEvent.click(screen.getByText('Save issue'));
  await waitFor(() => expect(updateIssue).toHaveBeenCalled());
  const patch = updateIssue.mock.calls[0]![0].patch;
  expect(patch.tenantFields).toMatchObject({
    [defId.note]: { value: { case: 'text', value: 'ready' } },
    [defId.points]: { value: { case: 'number', value: 3 } },
  });
  expect(patch.tenantFields[defId.area]).toBeUndefined();
  expect(patch.clearTenantFields).toEqual([]);
});

it('keeps unavailable type and option names and shows populated fields outside More fields', async () => {
  const updateIssue = vi.fn(async (_request: board.UpdateIssueRequest) => source);
  const source = issue(7n, 'Seven', {
    tenantTypeId: defId.incident,
    tenantTypeName: 'Incident',
    tenantFields: {
      [defId.urgency]: { value: { case: 'singleSelect', value: optId.unavailable } },
      [defId.platforms]: { value: { case: 'multiSelect', value: { values: [optId.linux, optId.retired, optId.bsd] } } },
    },
    tenantOptionNames: { [defId.urgency]: 'Critical' },
    tenantSelectedOptions: {
      [defId.platforms]: {
        options: [
          { id: optId.linux, name: 'Linux' },
          { id: optId.retired, name: 'Solaris', retired: true },
          { id: optId.bsd, name: 'FreeBSD' },
        ],
      },
    },
  });
  renderWithClient(
    <IssueDetail {...props} />,
    client({ updateIssue, listTenantIssueDefinitions: async () => definitions() }, source),
  );
  expect(await screen.findByLabelText('Shared issue type')).toHaveDisplayValue('Incident (unavailable)');
  expect(await screen.findByLabelText('Urgency')).toHaveDisplayValue('Critical (unavailable)');
  const solaris = screen.getByLabelText('Solaris (retired)');
  expect(solaris).toBeChecked();
  expect(screen.getByLabelText('FreeBSD (unavailable)')).toBeChecked();
  const more = within(screen.getByText('More fields').closest('details')!);
  expect(more.getByLabelText('Target date')).toBeInTheDocument();
  expect(more.queryByLabelText('Urgency')).not.toBeInTheDocument();
  expect(more.queryByRole('listbox', { name: 'Platforms' })).not.toBeInTheDocument();
  await userEvent.click(screen.getByText('Save issue'));
  await waitFor(() => expect(updateIssue).toHaveBeenCalled());
  const patch = updateIssue.mock.calls[0]![0].patch!;
  expect(patch.tenantTypeChange).toEqual({ case: 'tenantTypeId', value: defId.incident });
  expect(patch.tenantFields).toEqual({});
  expect(patch.clearTenantFields).toEqual([]);
  await userEvent.click(solaris);
  expect(screen.queryByLabelText('Solaris (retired)')).not.toBeInTheDocument();
});
