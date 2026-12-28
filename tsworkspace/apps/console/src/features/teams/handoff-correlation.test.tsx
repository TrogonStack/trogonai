import { fireEvent, render, screen, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { expect, it, vi } from 'vitest';

import type { HandoffEntry } from './activity-client';
import { correlatedFor, HandoffCorrelation } from './handoff-correlation';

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

const original = entry();
const reply = entry({
  handoffId: 'msg-reply-9',
  senderAgentId: 'agent:remy',
  recipientAgentId: 'agent:quinn',
  status: 'queued',
  replyTo: 'msg-private-9',
  revision: 2n,
  timestampMs: 1_700_000_000_050n,
});
const secondReply = entry({
  handoffId: 'msg-reply-10',
  senderAgentId: 'agent:remy',
  recipientAgentId: 'agent:quinn',
  status: 'acknowledged',
  replyTo: 'msg-private-9',
  revision: 3n,
  timestampMs: 1_700_000_000_100n,
});

it('correlates replies by exact replyTo and inverse agents only', () => {
  const sameDirection = entry({
    handoffId: 'msg-spoof',
    senderAgentId: 'agent:quinn',
    recipientAgentId: 'agent:remy',
    replyTo: 'msg-private-9',
    status: 'queued',
    revision: 4n,
  });
  const wrongTarget = entry({
    handoffId: 'msg-other',
    senderAgentId: 'agent:remy',
    recipientAgentId: 'agent:quinn',
    replyTo: 'msg-other-parent',
    status: 'queued',
    revision: 5n,
  });
  const nearby = entry({
    handoffId: 'msg-nearby',
    senderAgentId: 'agent:remy',
    recipientAgentId: 'agent:quinn',
    replyTo: '',
    status: 'queued',
    revision: 6n,
    timestampMs: 1_700_000_000_001n,
  });

  expect(
    correlatedFor(original, [original, reply, secondReply, sameDirection, wrongTarget, nearby]).related.map(
      (item) => item.handoffId,
    ),
  ).toEqual(['msg-reply-9', 'msg-reply-10']);
});

it('finds the parent from a reply with inverse agents', () => {
  expect(correlatedFor(reply, [original, reply])).toEqual({
    kind: 'reply',
    related: [original],
    missingParent: false,
  });
});

it('treats a replyTo match with non-inverse agents as a missing parent', () => {
  const mismatched = entry({
    handoffId: 'msg-private-9',
    senderAgentId: 'agent:ada',
    recipientAgentId: 'agent:sol',
  });
  expect(correlatedFor(reply, [mismatched, reply])).toEqual({
    kind: 'reply',
    related: [],
    missingParent: true,
  });
});

it('reports a missing parent honestly when the bounded page omits it', () => {
  expect(correlatedFor(reply, [reply])).toEqual({
    kind: 'reply',
    related: [],
    missingParent: true,
  });
});

it('selects a correlated reply and shows work status without private bodies', async () => {
  const user = userEvent.setup();
  const onSelect = vi.fn();
  const withWork = entry({
    ...original,
    automaticTaskId: '0123456789abcdef0123456789abcdef',
    automaticWorkStatus: 'claimed',
    requestedWork: { roleId: 'reviewer', budget: 3n, requiredCapabilities: ['verify'] },
  });
  render(
    <HandoffCorrelation selected={reply} entries={[withWork, reply]} workEntries={[withWork]} onSelect={onSelect} />,
  );

  const region = screen.getByRole('region', { name: 'Correlated handoff exchange' });
  expect(within(region).getByText('Original request')).toBeVisible();
  const button = within(region).getByRole('button', {
    name: /original request, msg-private-9, accepted, Work claimed/,
  });
  expect(within(button).getByLabelText('Automatic work status')).toHaveTextContent('Work claimed');
  expect(within(region).queryByText(/sealed|message body/i)).toBeNull();
  expect(within(region).queryByText('reviewer')).toBeNull();
  expect(within(region).queryByText('0123456789abcdef0123456789abcdef')).toBeNull();

  button.focus();
  await user.keyboard('{Enter}');
  expect(onSelect).toHaveBeenCalledExactlyOnceWith('msg-private-9');
});

it('lists correlated replies for an original and activates them from the keyboard', async () => {
  const user = userEvent.setup();
  const onSelect = vi.fn();
  render(<HandoffCorrelation selected={original} entries={[original, reply, secondReply]} onSelect={onSelect} />);

  const region = screen.getByRole('region', { name: 'Correlated handoff exchange' });
  expect(within(region).getByText('Correlated replies')).toBeVisible();
  expect(within(region).getByText('2')).toBeVisible();
  const first = within(region).getByRole('button', { name: /reply, msg-reply-9, queued/ });
  fireEvent.click(within(region).getByRole('button', { name: /reply, msg-reply-10, acknowledged/ }));
  expect(onSelect).toHaveBeenCalledExactlyOnceWith('msg-reply-10');
  first.focus();
  await user.keyboard('{Enter}');
  expect(onSelect).toHaveBeenLastCalledWith('msg-reply-9');
});

it('states when no correlated replies exist on the page', () => {
  render(<HandoffCorrelation selected={original} entries={[original]} onSelect={vi.fn()} />);
  expect(screen.getByRole('status')).toHaveTextContent('No correlated replies on this activity page.');
});

it('states when the original request is absent from the page', () => {
  render(<HandoffCorrelation selected={reply} entries={[reply]} onSelect={vi.fn()} />);
  expect(screen.getByRole('status')).toHaveTextContent('Original request is not on this activity page.');
});
