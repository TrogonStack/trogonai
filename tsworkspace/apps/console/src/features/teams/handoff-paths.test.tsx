import { fireEvent, render, screen, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { expect, it, vi } from 'vitest';

import type { HandoffEntry } from './activity-client';
import { HandoffPaths, MAX_VISIBLE_HANDOFF_PATHS } from './handoff-paths';

function entry(overrides: Partial<HandoffEntry> = {}): HandoffEntry {
  return {
    handoffId: 'handoff-1',
    senderAgentId: 'agent:quinn',
    recipientAgentId: 'agent:remy',
    status: 'queued',
    replyTo: '',
    revision: 1n,
    timestampMs: 1_700_000_000_000n,
    ...overrides,
  };
}

it('returns null when there are no entries', () => {
  const { container } = render(<HandoffPaths entries={[]} onSelect={vi.fn()} />);
  expect(container).toBeEmptyDOMElement();
});

it('separates mixed directions and reply traffic into distinct directed paths', () => {
  const onSelect = vi.fn();
  render(
    <HandoffPaths
      onSelect={onSelect}
      entries={[
        entry({
          handoffId: 'h-forward',
          senderAgentId: 'agent:quinn',
          recipientAgentId: 'agent:remy',
          status: 'accepted',
          revision: 2n,
          timestampMs: 1_700_000_000_100n,
        }),
        entry({
          handoffId: 'h-forward-older',
          senderAgentId: 'agent:quinn',
          recipientAgentId: 'agent:remy',
          status: 'queued',
          revision: 1n,
          timestampMs: 1_700_000_000_000n,
        }),
        entry({
          handoffId: 'h-reply',
          senderAgentId: 'agent:remy',
          recipientAgentId: 'agent:quinn',
          status: 'paused',
          replyTo: 'msg-private-9',
          revision: 3n,
          timestampMs: 1_700_000_000_200n,
        }),
      ]}
    />,
  );

  const list = screen.getByRole('list');
  const forward = screen.getByRole('button', { name: /agent:quinn to agent:remy/ });
  const reply = screen.getByRole('button', { name: /agent:remy to agent:quinn/ });
  expect(within(list).getAllByRole('button')).toHaveLength(2);
  expect(forward).toHaveAccessibleName(/2 exchanges, latest accepted/);
  expect(reply).toHaveAccessibleName(/1 exchange, latest paused/);
  expect(screen.queryByText(/msg-private-9/)).toBeNull();
  expect(screen.queryByText(/h-forward/)).toBeNull();
  expect(screen.queryByText(/h-reply/)).toBeNull();

  fireEvent.click(reply);
  expect(onSelect).toHaveBeenCalledExactlyOnceWith('h-reply');
  expect(forward).toHaveAttribute('aria-pressed', 'false');
});

it('selects the latest handoff for a path with keyboard activation', async () => {
  const user = userEvent.setup();
  const onSelect = vi.fn();
  render(
    <HandoffPaths
      onSelect={onSelect}
      entries={[
        entry({
          handoffId: 'older',
          status: 'queued',
          revision: 1n,
          timestampMs: 1_700_000_000_000n,
        }),
        entry({
          handoffId: 'newer',
          status: 'paused',
          revision: 2n,
          timestampMs: 1_700_000_000_050n,
        }),
      ]}
    />,
  );

  const path = screen.getByRole('button', { name: /agent:quinn to agent:remy/ });
  path.focus();
  await user.keyboard('{Enter}');
  expect(onSelect).toHaveBeenCalledExactlyOnceWith('newer');
  expect(path).toHaveAccessibleName(/2 exchanges, latest paused/);
});

it('bounds the display and explains overflow deterministically', () => {
  const entries = Array.from({ length: MAX_VISIBLE_HANDOFF_PATHS + 3 }, (_, index) =>
    entry({
      handoffId: `handoff-${index}`,
      senderAgentId: `agent:sender-${String(index).padStart(2, '0')}`,
      recipientAgentId: 'agent:hub',
      status: index % 2 === 0 ? 'queued' : 'accepted',
      revision: BigInt(index + 1),
      timestampMs: 1_700_000_000_000n + BigInt(index),
    }),
  );

  render(<HandoffPaths entries={entries} onSelect={vi.fn()} />);

  const buttons = screen.getAllByRole('button');
  expect(buttons).toHaveLength(MAX_VISIBLE_HANDOFF_PATHS);
  // Newest directed pairs first: highest index appears first.
  expect(buttons[0]).toHaveAccessibleName(/agent:sender-10 to agent:hub/);
  expect(buttons[MAX_VISIBLE_HANDOFF_PATHS - 1]).toHaveAccessibleName(/agent:sender-03 to agent:hub/);
  expect(screen.queryByRole('button', { name: /agent:sender-02 to agent:hub/ })).toBeNull();
  expect(screen.getByRole('note')).toHaveTextContent(
    `Showing the ${MAX_VISIBLE_HANDOFF_PATHS} most recent paths out of ${entries.length}.`,
  );
});

it('clears pressed selection when entries change', () => {
  const onSelect = vi.fn();
  const first = [
    entry({
      handoffId: 'keep-me',
      senderAgentId: 'agent:ada',
      recipientAgentId: 'agent:sol',
      status: 'queued',
    }),
  ];
  const { rerender } = render(<HandoffPaths selectedId="keep-me" entries={first} onSelect={onSelect} />);
  const path = screen.getByRole('button', { name: /agent:ada to agent:sol/ });
  fireEvent.click(path);
  expect(path).toHaveAttribute('aria-pressed', 'true');

  rerender(
    <HandoffPaths
      selectedId="keep-me"
      onSelect={onSelect}
      entries={[
        entry({
          handoffId: 'other',
          senderAgentId: 'agent:ada',
          recipientAgentId: 'agent:sol',
          status: 'paused',
          revision: 2n,
          timestampMs: 1_700_000_000_100n,
        }),
      ]}
    />,
  );

  expect(screen.getByRole('button', { name: /agent:ada to agent:sol/ })).toHaveAttribute('aria-pressed', 'false');
});
