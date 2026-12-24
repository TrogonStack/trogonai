import { create, type MessageInitShape } from '@bufbuild/protobuf';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { render, screen, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { board } from '@trogonai/proto';
import { describe, expect, it, vi } from 'vitest';

import type { BoardClient } from '../client';
import { BoardClientProvider } from '../context';
import { InboxBadge } from './inbox-badge';
import { InboxScreen, type InboxNavigation } from './inbox-screen';

const item = (overrides: MessageInitShape<typeof board.InboxItemSchema> = {}) =>
  create(board.InboxItemSchema, {
    issueId: 'iss-1',
    issueNumber: 1n,
    title: 'Private inbox scenario',
    revision: 7n,
    unread: true,
    preview: '@observer please review',
    reasons: [{ kind: 'review_request', sourceId: 'triage:1' }],
    ...overrides,
  });

const inbox = (items: board.InboxItem[]) =>
  create(board.ReadInboxResponseSchema, { unreadCount: BigInt(items.length), items });

function setup(client: Partial<Record<keyof BoardClient, unknown>>, navigation?: Partial<InboxNavigation>) {
  const nav = { openIssue: vi.fn(), openTask: vi.fn(), ...navigation };
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  render(
    <QueryClientProvider client={queryClient}>
      <BoardClientProvider client={client as BoardClient}>
        <InboxBadge boardId="brd-1" />
        <InboxScreen boardId="brd-1" navigation={nav} />
      </BoardClientProvider>
    </QueryClientProvider>,
  );
  return nav;
}

describe('InboxScreen', () => {
  // React reports a missing key once per component, so this runs before any other task-only row renders.
  it('keys each task-only row by its thread', async () => {
    const error = vi.spyOn(console, 'error').mockImplementation(() => {});
    const first = item({ issueId: undefined, issueNumber: 0n, threadId: 'thr-1', title: 'First task' });
    const second = item({ issueId: undefined, issueNumber: 0n, threadId: 'thr-2', title: 'Second task' });
    setup({ readInbox: vi.fn(async () => inbox([first, second])) });
    expect(await screen.findByRole('button', { name: 'Open Second task' })).toBeInTheDocument();
    expect(error.mock.calls.flat().join(' ')).not.toContain('"key"');
    error.mockRestore();
  });

  it('lists unread attention with reasons, the summary and the badge', async () => {
    setup({ readInbox: vi.fn(async () => inbox([item()])) });
    expect(await screen.findByRole('button', { name: /Private inbox scenario/ })).toBeInTheDocument();
    expect(screen.getByText('Review requested')).toBeInTheDocument();
    expect(screen.getByText('1 unread item')).toBeInTheDocument();
    expect(screen.getByLabelText('1 unread')).toBeInTheDocument();
  });

  it('marks an item read through its revision and reloads the inbox', async () => {
    let items = [item()];
    const readInbox = vi.fn(async () => inbox(items));
    const markInboxRead = vi.fn(async () => {
      items = [];
      return inbox(items);
    });
    setup({ readInbox, markInboxRead });
    await userEvent.click(await screen.findByRole('button', { name: 'Mark read' }));
    expect(await screen.findByText('No unread attention.')).toBeInTheDocument();
    expect(markInboxRead).toHaveBeenCalledWith({
      boardId: 'brd-1',
      target: { case: 'issueId', value: 'iss-1' },
      throughRevision: 7n,
    });
    expect(screen.queryByLabelText('1 unread')).not.toBeInTheDocument();
  });

  it('dismisses, snoozes and reminds one hour ahead', async () => {
    const readInbox = vi.fn(async () => inbox([item()]));
    const dismissInboxItem = vi.fn(async () => inbox([]));
    const snoozeInboxItem = vi.fn(async () => inbox([]));
    const setInboxReminder = vi.fn(async () => inbox([]));
    setup({ readInbox, dismissInboxItem, snoozeInboxItem, setInboxReminder });
    const before = Date.now();
    await userEvent.click(await screen.findByRole('button', { name: 'Dismiss' }));
    expect(dismissInboxItem).toHaveBeenCalledWith({
      boardId: 'brd-1',
      target: { case: 'issueId', value: 'iss-1' },
      throughRevision: 7n,
    });
    await userEvent.click(await screen.findByRole('button', { name: 'Snooze 1 hour' }));
    const until = (snoozeInboxItem.mock.calls[0] as unknown as [{ untilMs: bigint }])[0].untilMs;
    expect(Number(until)).toBeGreaterThanOrEqual(before + 3_600_000);
    await userEvent.click(await screen.findByRole('button', { name: 'Remind me' }));
    const at = (setInboxReminder.mock.calls[0] as unknown as [{ remindAtMs: bigint }])[0].remindAtMs;
    expect(Number(at)).toBeGreaterThanOrEqual(before + 3_600_000);
  });

  it('opens the issue with its comment from the title', async () => {
    const nav = setup({ readInbox: vi.fn(async () => inbox([item({ commentId: 'c-9' })])) });
    await userEvent.click(await screen.findByRole('button', { name: 'Open Private inbox scenario' }));
    expect(nav.openIssue).toHaveBeenCalledWith('iss-1', 'c-9');
  });

  it('sends task-only attention to the channel inspector and offers permission review', async () => {
    const task = item({ issueId: undefined, issueNumber: 0n, threadId: 'thr-1', title: 'Task', commentId: 'm-1' });
    const withPermission = item({
      issueId: 'iss-2',
      threadId: 'thr-2',
      title: 'Needs permission',
      reasons: [{ kind: 'review_request', sourceId: 'permission:abc' }],
    });
    const nav = setup({ readInbox: vi.fn(async () => inbox([task, withPermission])) });
    await userEvent.click(await screen.findByRole('button', { name: 'Open Task' }));
    expect(nav.openTask).toHaveBeenCalledWith('thr-1', 'm-1');
    expect(nav.openIssue).not.toHaveBeenCalled();
    const rows = screen.getAllByRole('listitem');
    expect(within(rows[0]!).queryByRole('button', { name: 'Review permission' })).not.toBeInTheDocument();
    await userEvent.click(within(rows[1]!).getByRole('button', { name: 'Review permission' }));
    expect(nav.openTask).toHaveBeenLastCalledWith('thr-2', undefined);
  });

  it('addresses task-only attention by its thread', async () => {
    const task = item({ issueId: undefined, issueNumber: 0n, threadId: 'thr-1', title: 'Task' });
    const markInboxRead = vi.fn(async () => inbox([]));
    setup({ readInbox: vi.fn(async () => inbox([task])), markInboxRead });
    await userEvent.click(await screen.findByRole('button', { name: 'Mark read' }));
    expect(markInboxRead).toHaveBeenCalledWith({
      boardId: 'brd-1',
      target: { case: 'threadId', value: 'thr-1' },
      throughRevision: 7n,
    });
  });

  it('empties the list and the badge when a refresh fails, then recovers', async () => {
    const readInbox = vi
      .fn()
      .mockResolvedValueOnce(inbox([item()]))
      .mockRejectedValueOnce(new Error('Inbox unavailable'))
      .mockResolvedValue(inbox([]));
    setup({ readInbox });
    await screen.findByRole('button', { name: /Private inbox scenario/ });
    await userEvent.click(screen.getByRole('button', { name: 'Refresh' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('Inbox unavailable');
    expect(screen.queryByRole('button', { name: /Private inbox scenario/ })).not.toBeInTheDocument();
    expect(screen.queryByLabelText('1 unread')).not.toBeInTheDocument();
    await userEvent.click(screen.getByRole('button', { name: 'Refresh' }));
    expect(await screen.findByText('No unread attention.')).toBeInTheDocument();
  });

  it('shows a failed item action', async () => {
    const markInboxRead = vi.fn(async () => {
      throw new Error('revision moved');
    });
    setup({ readInbox: vi.fn(async () => inbox([item()])), markInboxRead });
    await userEvent.click(await screen.findByRole('button', { name: 'Mark read' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('revision moved');
  });
});

it('refreshes a review request after reassignment, snooze, return and acceptance', async () => {
  let items = [item()];
  const readInbox = vi.fn(async () => inbox(items));
  const clear = async () => {
    items = [];
    return inbox(items);
  };
  setup({ readInbox, markInboxRead: clear, snoozeInboxItem: clear });
  const refresh = async (next: board.InboxItem[]) => {
    items = next;
    await userEvent.click(screen.getByRole('button', { name: 'Refresh' }));
  };
  await userEvent.click(await screen.findByText('Mark read'));
  await screen.findByText('No unread attention.');
  await refresh([item({ revision: 8n })]);
  expect(await screen.findByText('Review requested')).toBeVisible();
  await userEvent.click(screen.getByText('Snooze 1 hour'));
  await screen.findByText('No unread attention.');
  await refresh([item({ revision: 9n })]);
  expect(await screen.findByText('1 unread item')).toBeVisible();
  await refresh([]);
  expect(await screen.findByText('No unread attention.')).toBeVisible();
  expect(screen.queryByLabelText('1 unread')).not.toBeInTheDocument();
});
