import { create, type MessageInitShape } from '@bufbuild/protobuf';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { board } from '@trogonai/proto';
import { describe, expect, it, vi } from 'vitest';

import type { BoardClient } from '../client';
import { BoardClientProvider } from '../context';
import { boardKeys } from '../query-keys';
import { TriageScreen } from './triage-screen';

const entry = (overrides: MessageInitShape<typeof board.IssueTriageEntrySchema> = {}) =>
  create(board.IssueTriageEntrySchema, {
    id: 'tri-1',
    issueId: 'iss-1',
    revision: 3n,
    state: 'pending',
    reviewer: 'owner',
    ruleId: 'billing',
    ...overrides,
  });

const entries = (...list: board.IssueTriageEntry[]) => create(board.IssueTriageEntriesSchema, { entries: list });
const decision = (applied = true) => create(board.IssueTriageDecisionResultSchema, { applied });

function setup(client: Partial<Record<keyof BoardClient, unknown>>, queryClient?: QueryClient) {
  const full = {
    getIssue: vi.fn(async () => create(board.IssueSchema, { id: 'iss-1', number: 4n, title: 'Intake report' })),
    ...client,
  };
  const cache = queryClient ?? new QueryClient({ defaultOptions: { queries: { retry: false } } });
  render(
    <QueryClientProvider client={cache}>
      <BoardClientProvider client={full as unknown as BoardClient}>
        <TriageScreen boardId="brd-1" />
      </BoardClientProvider>
    </QueryClientProvider>,
  );
  return full;
}

const row = async (name: RegExp | string) => within(await screen.findByRole('article', { name }));

describe('TriageScreen', () => {
  it('lists the active queue with issue titles and entry details', async () => {
    const listIssueTriage = vi.fn(async () => entries(entry()));
    setup({ listIssueTriage });
    expect(await screen.findByRole('heading', { name: '#4 Intake report' })).toBeInTheDocument();
    expect(screen.getByText('State: pending · Reviewer: owner · Rule: billing')).toBeInTheDocument();
    expect(listIssueTriage).toHaveBeenCalledWith({ boardId: 'brd-1', view: 'active' }, expect.anything());
  });

  it('falls back to the issue id when the issue is unavailable', async () => {
    setup({
      listIssueTriage: async () => entries(entry()),
      getIssue: async () => {
        throw new Error('gone');
      },
    });
    expect(await screen.findByRole('heading', { name: 'iss-1' })).toBeInTheDocument();
  });

  it('switches the queue', async () => {
    const listIssueTriage = vi.fn(async () => entries());
    setup({ listIssueTriage });
    expect(await screen.findByText('No triage entries in this queue.')).toBeInTheDocument();
    await userEvent.selectOptions(screen.getByLabelText('Queue'), 'all');
    await vi.waitFor(() =>
      expect(listIssueTriage).toHaveBeenLastCalledWith({ boardId: 'brd-1', view: 'all' }, expect.anything()),
    );
  });

  it('accepts an entry with a classification and assignee at its revision', async () => {
    const acceptIssueTriage = vi.fn(async () => decision());
    const listIssueTriage = vi
      .fn()
      .mockResolvedValueOnce(entries(entry()))
      .mockResolvedValue(
        entries(
          entry({
            state: 'accepted',
            decision: { outcome: 'accepted', classification: 'Bug', assignee: 'owner' },
          }),
        ),
      );
    setup({ listIssueTriage, acceptIssueTriage });
    const view = await row(/tri-1/);
    await userEvent.selectOptions(view.getByLabelText('Triage action'), 'accept');
    await userEvent.type(view.getByLabelText('Classification'), 'Bug');
    await userEvent.type(view.getByLabelText('Assignee'), 'owner');
    await userEvent.click(view.getByRole('button', { name: 'Apply' }));
    expect(acceptIssueTriage).toHaveBeenCalledWith({
      boardId: 'brd-1',
      entryId: 'tri-1',
      ifRevision: 3n,
      classification: 'Bug',
      assignee: 'owner',
    });
    expect(await screen.findByText(/Decision: accepted/)).toBeInTheDocument();
    expect(screen.queryByLabelText('Triage action')).not.toBeInTheDocument();
  });

  it('refreshes the issues slice after a decision', async () => {
    const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    queryClient.setQueryData(boardKeys.slice('brd-1', 'issues'), ['cached']);
    queryClient.setQueryData(boardKeys.slice('other', 'issues'), ['cached']);
    const declineIssueTriage = vi.fn(async () => decision());
    setup({ listIssueTriage: vi.fn(async () => entries(entry())), declineIssueTriage }, queryClient);
    const view = await row(/tri-1/);
    await userEvent.selectOptions(view.getByLabelText('Triage action'), 'decline');
    await userEvent.type(view.getByLabelText('Reason'), 'Not a bug');
    await userEvent.click(view.getByRole('button', { name: 'Apply' }));
    await waitFor(() => expect(declineIssueTriage).toHaveBeenCalled());
    await waitFor(() =>
      expect(queryClient.getQueryState(boardKeys.slice('brd-1', 'issues'))?.isInvalidated).toBe(true),
    );
    expect(queryClient.getQueryState(boardKeys.slice('other', 'issues'))?.isInvalidated).toBe(false);
  });

  it('requires the fields of the chosen action', async () => {
    const declineIssueTriage = vi.fn(async () => decision());
    setup({ listIssueTriage: async () => entries(entry()), declineIssueTriage });
    const view = await row(/tri-1/);
    await userEvent.selectOptions(view.getByLabelText('Triage action'), 'decline');
    await userEvent.click(view.getByRole('button', { name: 'Apply' }));
    expect(await view.findByText('Reason is required.')).toBeInTheDocument();
    expect(declineIssueTriage).not.toHaveBeenCalled();
    await userEvent.type(view.getByLabelText('Reason'), 'Out of scope');
    await userEvent.click(view.getByRole('button', { name: 'Apply' }));
    expect(declineIssueTriage).toHaveBeenCalledWith({
      boardId: 'brd-1',
      entryId: 'tri-1',
      ifRevision: 3n,
      reason: 'Out of scope',
    });
  });

  it('takes, reassigns and marks duplicates', async () => {
    const takeIssueTriage = vi.fn(async () => entry());
    const reassignIssueTriage = vi.fn(async () => entry());
    const duplicateIssueTriage = vi.fn(async () => decision());
    setup({
      listIssueTriage: async () => entries(entry()),
      takeIssueTriage,
      reassignIssueTriage,
      duplicateIssueTriage,
    });
    const view = await row(/tri-1/);
    const action = view.getByLabelText('Triage action');
    await userEvent.selectOptions(action, 'take');
    await userEvent.click(view.getByRole('button', { name: 'Apply' }));
    expect(takeIssueTriage).toHaveBeenCalledWith({ boardId: 'brd-1', entryId: 'tri-1', ifRevision: 3n });
    await userEvent.selectOptions(action, 'reassign');
    await userEvent.type(view.getByLabelText('Reviewer'), 'observer');
    await userEvent.click(view.getByRole('button', { name: 'Apply' }));
    expect(reassignIssueTriage).toHaveBeenCalledWith({
      boardId: 'brd-1',
      entryId: 'tri-1',
      ifRevision: 3n,
      reviewer: 'observer',
    });
    await userEvent.selectOptions(action, 'duplicate');
    await userEvent.type(view.getByLabelText('Canonical issue'), '#2');
    await userEvent.click(view.getByRole('button', { name: 'Apply' }));
    expect(duplicateIssueTriage).toHaveBeenCalledWith({
      boardId: 'brd-1',
      entryId: 'tri-1',
      ifRevision: 3n,
      target: '#2',
    });
  });

  it('snoozes for a positive number of minutes only', async () => {
    const snoozeIssueTriage = vi.fn(async () => entry());
    setup({ listIssueTriage: async () => entries(entry()), snoozeIssueTriage });
    const view = await row(/tri-1/);
    await userEvent.selectOptions(view.getByLabelText('Triage action'), 'snooze');
    await userEvent.type(view.getByLabelText('Snooze minutes'), '0');
    await userEvent.click(view.getByRole('button', { name: 'Apply' }));
    expect(await view.findByText('Enter a positive number of minutes.')).toBeInTheDocument();
    expect(snoozeIssueTriage).not.toHaveBeenCalled();
    await userEvent.clear(view.getByLabelText('Snooze minutes'));
    await userEvent.type(view.getByLabelText('Snooze minutes'), '30');
    const before = Date.now();
    await userEvent.click(view.getByRole('button', { name: 'Apply' }));
    const [request] = snoozeIssueTriage.mock.calls[0] as unknown as [{ untilMs: bigint; ifRevision: bigint }];
    expect(request.ifRevision).toBe(3n);
    expect(Number(request.untilMs)).toBeGreaterThanOrEqual(before + 30 * 60_000);
  });

  it('shows a rejected action and keeps the controls', async () => {
    setup({
      listIssueTriage: async () => entries(entry()),
      takeIssueTriage: async () => {
        throw new Error('revision moved');
      },
    });
    const view = await row(/tri-1/);
    await userEvent.selectOptions(view.getByLabelText('Triage action'), 'take');
    await userEvent.click(view.getByRole('button', { name: 'Apply' }));
    expect(await view.findByRole('alert')).toHaveTextContent('revision moved');
    expect(view.getByLabelText('Triage action')).toBeInTheDocument();
  });

  it('hides the controls of a decided entry and shows the decision', async () => {
    setup({
      listIssueTriage: async () =>
        entries(entry({ state: 'declined', decision: { outcome: 'declined', reason: 'Out of scope' } })),
    });
    expect(await screen.findByText(/Decision: declined · Reason: Out of scope/)).toBeInTheDocument();
    expect(screen.queryByLabelText('Triage action')).not.toBeInTheDocument();
  });

  it('shows a load failure', async () => {
    setup({
      listIssueTriage: async () => {
        throw new Error('boom');
      },
    });
    expect(await screen.findByRole('alert')).toHaveTextContent('boom');
  });
});
