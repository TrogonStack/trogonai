import { fireEvent, render, screen, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { expect, it, vi } from 'vitest';

import type { HandoffEntry } from './activity-client';
import { MAX_VISIBLE_PENDING_REPLIES, PendingReplies } from './pending-replies';

function entry(overrides: Partial<HandoffEntry> = {}): HandoffEntry {
  return {
    handoffId: 'msg-private-9',
    senderAgentId: 'agent:quinn',
    recipientAgentId: 'agent:remy',
    status: 'accepted',
    replyTo: '',
    revision: 1n,
    timestampMs: 1_700_000_000_000n,
    ...overrides,
  };
}

function pair(
  index: number,
  overrides: { original?: Partial<HandoffEntry>; reply?: Partial<HandoffEntry> } = {},
): HandoffEntry[] {
  const id = String(index).padStart(2, '0');
  const original = entry({
    handoffId: `msg-private-${id}`,
    senderAgentId: `agent:sender-${id}`,
    recipientAgentId: 'agent:reviewer',
    revision: BigInt(index * 2 + 1),
    timestampMs: 1_700_000_000_000n + BigInt(index),
    ...overrides.original,
  });
  const reply = entry({
    handoffId: `msg-reply-${id}`,
    senderAgentId: original.recipientAgentId,
    recipientAgentId: original.senderAgentId,
    status: 'queued',
    replyTo: original.handoffId,
    revision: BigInt(index * 2 + 2),
    timestampMs: original.timestampMs + 1n,
    ...overrides.reply,
  });
  return [original, reply];
}

it('returns null when this page has no unacknowledged correlated replies', () => {
  const { container } = render(
    <PendingReplies
      onSelect={vi.fn()}
      entries={[
        entry({ status: 'accepted' }),
        entry({
          handoffId: 'msg-reply-acked',
          senderAgentId: 'agent:remy',
          recipientAgentId: 'agent:quinn',
          status: 'acknowledged',
          replyTo: 'msg-private-9',
          revision: 2n,
        }),
        entry({
          handoffId: 'msg-orphan',
          senderAgentId: 'agent:remy',
          recipientAgentId: 'agent:quinn',
          status: 'queued',
          replyTo: 'msg-missing',
          revision: 3n,
        }),
      ]}
    />,
  );
  expect(container).toBeEmptyDOMElement();
});

it('lists exact pending replies with reply direction, reply status, and page scope', () => {
  const onSelect = vi.fn();
  render(
    <PendingReplies
      onSelect={onSelect}
      entries={[
        ...pair(1, {
          original: { handoffId: 'msg-private-a', senderAgentId: 'agent:quinn', recipientAgentId: 'agent:remy' },
          reply: {
            handoffId: 'msg-reply-a',
            status: 'paused',
            reservedTurns: 1,
            turnLimit: 3,
            replyTo: 'msg-private-a',
          },
        }),
        entry({ handoffId: 'msg-unpaired', status: 'queued', revision: 9n }),
        ...pair(2, {
          original: {
            handoffId: 'msg-private-b',
            senderAgentId: 'agent:ada',
            recipientAgentId: 'agent:sol',
            timestampMs: 1_700_000_000_200n,
          },
          reply: {
            handoffId: 'msg-reply-b',
            status: 'turn_reserved',
            replyTo: 'msg-private-b',
            timestampMs: 1_700_000_000_201n,
          },
        }),
      ]}
    />,
  );

  const section = screen.getByRole('region', { name: 'Pending replies' });
  expect(within(section).getByText('Pending replies')).toBeVisible();
  expect(within(section).getByText('2')).toBeVisible();
  expect(within(section).getByText(/original request on this page/i)).toBeVisible();
  expect(within(section).getByText(/awaiting acknowledgment/i)).toBeVisible();
  expect(within(section).queryByRole('button', { name: /Approve|Retire|Resume/i })).toBeNull();
  expect(within(section).queryByText(/msg-private-a|msg-private-b|msg-unpaired/)).toBeNull();
  expect(within(section).queryByText(/sealed|message body|tool approval/i)).toBeNull();

  const first = screen.getByRole('button', {
    name: /agent:sol to agent:ada, Turn reserved, msg-reply-b/,
  });
  const second = screen.getByRole('button', {
    name: /agent:remy to agent:quinn, paused, Automatic turns reserved · 1 of 3, msg-reply-a/,
  });
  expect(within(section).getAllByRole('button')).toHaveLength(2);
  expect(within(first).getByText('agent:ada')).toBeVisible();
  expect(within(first).getByText('agent:sol')).toBeVisible();
  expect(within(first).getByText('ID msg-reply-b')).toBeVisible();
  expect(within(first).getByText('Turn reserved')).toBeVisible();
  expect(within(second).getByLabelText('Automatic turns reserved')).toHaveTextContent(
    'Automatic turns reserved · 1 of 3',
  );
  expect(within(section).queryByText(/complete|completed|authorized/i)).toBeNull();

  fireEvent.click(second);
  expect(onSelect).toHaveBeenCalledExactlyOnceWith('msg-reply-a');
});

it('selects a pending reply with keyboard activation', async () => {
  const user = userEvent.setup();
  const onSelect = vi.fn();
  const entries = [
    ...pair(1, {
      original: { handoffId: 'msg-private-a', senderAgentId: 'agent:quinn', recipientAgentId: 'agent:remy' },
      reply: { handoffId: 'msg-reply-a', status: 'queued', replyTo: 'msg-private-a' },
    }),
    ...pair(2, {
      original: {
        handoffId: 'msg-private-b',
        senderAgentId: 'agent:ada',
        recipientAgentId: 'agent:sol',
        timestampMs: 1_700_000_000_100n,
      },
      reply: {
        handoffId: 'msg-reply-b',
        status: 'paused',
        replyTo: 'msg-private-b',
        timestampMs: 1_700_000_000_101n,
      },
    }),
  ];
  render(<PendingReplies selectedId="msg-reply-a" entries={entries} onSelect={onSelect} />);

  const selected = screen.getByRole('button', { name: /msg-reply-a/ });
  const other = screen.getByRole('button', { name: /msg-reply-b/ });
  expect(selected).toHaveAttribute('aria-pressed', 'true');
  expect(other).toHaveAttribute('aria-pressed', 'false');
  other.focus();
  await user.keyboard('{Enter}');
  expect(onSelect).toHaveBeenCalledExactlyOnceWith('msg-reply-b');
});

it('drops a row once its reply is acknowledged and never invents missing replies', () => {
  const onSelect = vi.fn();
  const pending = pair(1, {
    original: { handoffId: 'msg-private-a', senderAgentId: 'agent:quinn', recipientAgentId: 'agent:remy' },
    reply: {
      handoffId: 'msg-reply-a',
      status: 'queued',
      replyTo: 'msg-private-a',
      reservedTurns: 2,
      turnLimit: 3,
    },
  });
  const { rerender } = render(<PendingReplies selectedId="msg-reply-a" entries={pending} onSelect={onSelect} />);
  expect(screen.getByRole('region', { name: 'Pending replies' })).toBeVisible();
  expect(screen.queryByText(/msg-private-a/)).toBeNull();

  rerender(
    <PendingReplies
      selectedId="msg-reply-a"
      onSelect={onSelect}
      entries={[
        pending[0]!,
        entry({
          ...pending[1]!,
          status: 'acknowledged',
          revision: 3n,
        }),
        entry({ handoffId: 'msg-waiting', status: 'accepted', revision: 4n }),
      ]}
    />,
  );
  expect(screen.queryByRole('region', { name: 'Pending replies' })).toBeNull();
});

it('bounds dense pages and explains overflow without speculative rows', () => {
  const entries = Array.from({ length: MAX_VISIBLE_PENDING_REPLIES + 3 }, (_, index) => pair(index)).flat();

  render(<PendingReplies entries={entries} onSelect={vi.fn()} />);

  const buttons = within(screen.getByRole('list')).getAllByRole('button');
  expect(buttons).toHaveLength(MAX_VISIBLE_PENDING_REPLIES);
  // Newest replies first.
  expect(buttons[0]).toHaveAccessibleName(/agent:reviewer to agent:sender-07/);
  expect(buttons[MAX_VISIBLE_PENDING_REPLIES - 1]).toHaveAccessibleName(/agent:reviewer to agent:sender-03/);
  expect(screen.queryByRole('button', { name: /agent:reviewer to agent:sender-02/ })).toBeNull();
  expect(screen.queryByRole('button', { name: /agent:reviewer to agent:sender-00/ })).toBeNull();
  expect(screen.getByRole('note')).toHaveTextContent(
    `Showing the ${MAX_VISIBLE_PENDING_REPLIES} most recent pending replies out of ${MAX_VISIBLE_PENDING_REPLIES + 3}.`,
  );
  expect(screen.getByText(String(MAX_VISIBLE_PENDING_REPLIES + 3))).toBeVisible();
});
