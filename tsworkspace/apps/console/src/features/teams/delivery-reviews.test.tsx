import { fireEvent, render, screen, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { expect, it, vi } from 'vitest';

import type { HandoffEntry } from './activity-client';
import { DeliveryReviews, MAX_VISIBLE_DELIVERY_REVIEWS } from './delivery-reviews';

function entry(overrides: Partial<HandoffEntry> = {}): HandoffEntry {
  return {
    handoffId: 'handoff-1',
    senderAgentId: 'agent:quinn',
    recipientAgentId: 'agent:remy',
    status: 'awaiting_review',
    replyTo: '',
    revision: 1n,
    timestampMs: 1_700_000_000_000n,
    ...overrides,
  };
}

it('returns null when nothing on this page awaits delivery review', () => {
  const { container } = render(
    <DeliveryReviews entries={[entry({ status: 'queued' }), entry({ status: 'accepted' })]} onSelect={vi.fn()} />,
  );
  expect(container).toBeEmptyDOMElement();
});

it('lists only awaiting_review rows with count and direction', () => {
  const onSelect = vi.fn();
  render(
    <DeliveryReviews
      onSelect={onSelect}
      entries={[
        entry({
          handoffId: 'review-a',
          senderAgentId: 'agent:quinn',
          recipientAgentId: 'agent:remy',
          replyTo: 'msg-private-9',
        }),
        entry({ handoffId: 'queued-1', status: 'queued' }),
        entry({
          handoffId: 'review-b',
          senderAgentId: 'agent:remy',
          recipientAgentId: 'agent:quinn',
          revision: 2n,
          timestampMs: 1_700_000_000_100n,
        }),
      ]}
    />,
  );

  const section = screen.getByRole('region', { name: 'Delivery reviews' });
  expect(within(section).getByText('Delivery reviews')).toBeVisible();
  expect(within(section).getByText('2')).toBeVisible();
  expect(within(section).getByText(/another Project administrator/i)).toBeVisible();
  expect(within(section).getByText(/only releases delivery/i)).toBeVisible();
  expect(within(section).queryByRole('button', { name: /Approve/i })).toBeNull();
  expect(within(section).queryByText(/msg-private-9/)).toBeNull();
  expect(within(section).queryByText(/sealed|message body|tool approval/i)).toBeNull();
  expect(within(section).getByText('ID review-a')).toBeVisible();
  expect(within(section).getByText('ID review-b')).toBeVisible();

  const first = screen.getByRole('button', {
    name: /agent:quinn to agent:remy, Awaiting a second administrator, review-a/,
  });
  const second = screen.getByRole('button', {
    name: /agent:remy to agent:quinn, Awaiting a second administrator, review-b/,
  });
  expect(within(section).getAllByRole('button')).toHaveLength(2);
  expect(within(first).getByText('agent:quinn')).toBeVisible();
  expect(within(second).getByText('agent:remy')).toBeVisible();
  expect(screen.queryByText('queued-1')).toBeNull();

  fireEvent.click(second);
  expect(onSelect).toHaveBeenCalledExactlyOnceWith('review-b');
});

it('selects a pending review with keyboard activation', async () => {
  const user = userEvent.setup();
  const onSelect = vi.fn();
  render(
    <DeliveryReviews
      onSelect={onSelect}
      selectedId="review-a"
      entries={[entry({ handoffId: 'review-a' }), entry({ handoffId: 'review-b', revision: 2n })]}
    />,
  );

  const first = screen.getByRole('button', { name: /review-a/ });
  const second = screen.getByRole('button', { name: /review-b/ });
  expect(first).toHaveAttribute('aria-pressed', 'true');
  expect(second).toHaveAttribute('aria-pressed', 'false');
  second.focus();
  await user.keyboard('{Enter}');
  expect(onSelect).toHaveBeenCalledExactlyOnceWith('review-b');
});

it('drops a row once it leaves awaiting_review without leaking private fields', () => {
  const onSelect = vi.fn();
  const pending = [
    entry({
      handoffId: 'review-a',
      replyTo: 'msg-secret',
      reservedTurns: 2,
      turnLimit: 3,
    }),
  ];
  const { rerender } = render(<DeliveryReviews selectedId="review-a" entries={pending} onSelect={onSelect} />);
  expect(screen.getByRole('region', { name: 'Delivery reviews' })).toBeVisible();
  expect(screen.queryByText(/msg-secret/)).toBeNull();
  expect(screen.queryByText(/2 of 3/)).toBeNull();

  rerender(
    <DeliveryReviews
      selectedId="review-a"
      onSelect={onSelect}
      entries={[entry({ handoffId: 'review-a', status: 'accepted', revision: 2n })]}
    />,
  );
  expect(screen.queryByRole('region', { name: 'Delivery reviews' })).toBeNull();
});

it('bounds dense pages and keeps page order', () => {
  const entries = Array.from({ length: MAX_VISIBLE_DELIVERY_REVIEWS + 3 }, (_, index) =>
    entry({
      handoffId: `review-${String(index).padStart(2, '0')}`,
      senderAgentId: `agent:sender-${String(index).padStart(2, '0')}`,
      recipientAgentId: 'agent:hub',
      revision: BigInt(index + 1),
      timestampMs: 1_700_000_000_000n + BigInt(index),
    }),
  );

  render(<DeliveryReviews entries={entries} onSelect={vi.fn()} />);

  const buttons = within(screen.getByRole('list')).getAllByRole('button');
  expect(buttons).toHaveLength(MAX_VISIBLE_DELIVERY_REVIEWS);
  expect(buttons[0]).toHaveAccessibleName(/agent:sender-00 to agent:hub/);
  expect(buttons[MAX_VISIBLE_DELIVERY_REVIEWS - 1]).toHaveAccessibleName(/agent:sender-07 to agent:hub/);
  expect(screen.queryByRole('button', { name: /agent:sender-08 to agent:hub/ })).toBeNull();
  fireEvent.click(screen.getByRole('button', { name: 'Show all 11 reviews on this page' }));
  expect(screen.getByRole('button', { name: /review-10/ })).toBeVisible();
  fireEvent.click(screen.getByRole('button', { name: 'Show fewer reviews' }));
  expect(screen.queryByRole('button', { name: /review-10/ })).toBeNull();
});
