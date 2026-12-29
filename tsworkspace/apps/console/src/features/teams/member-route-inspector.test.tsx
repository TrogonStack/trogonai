import { fireEvent, render, screen, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { expect, it, vi } from 'vitest';

import type { HandoffEntry } from './activity-client';
import type { DirectRoutes } from './direct-routes-client';
import { MemberRouteInspector } from './member-route-inspector';

function routes(overrides: Partial<DirectRoutes> = {}): DirectRoutes {
  return { revision: 1n, mode: 'mesh', supervisorAgentId: '', ...overrides };
}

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

function page(
  overrides: {
    routes?: DirectRoutes;
    memberIds?: readonly string[];
    entries?: readonly HandoffEntry[];
    onSelect?: (handoffId: string) => void;
  } = {},
) {
  return (
    <MemberRouteInspector
      routes={overrides.routes ?? routes()}
      memberIds={overrides.memberIds ?? ['agent:quinn', 'agent:remy', 'agent:sage']}
      entries={overrides.entries ?? []}
      onSelect={overrides.onSelect ?? vi.fn()}
    />
  );
}

function selectMember(agentId: string) {
  fireEvent.change(screen.getByLabelText('Team member'), { target: { value: agentId } });
}

it('asks for a Team member before mounting peer details', () => {
  render(page());
  const region = screen.getByRole('region', { name: 'Member routes' });
  expect(within(region).getByText('Member routes')).toBeVisible();
  expect(within(region).queryByRole('list')).toBeNull();
});

it('distinguishes saved routes from earlier traffic', () => {
  const onSelect = vi.fn();
  render(
    page({
      routes: routes({ mode: 'supervisor', supervisorAgentId: 'agent:quinn' }),
      onSelect,
      entries: [
        entry({
          handoffId: 'blocked-in',
          senderAgentId: 'agent:sage',
          recipientAgentId: 'agent:remy',
          status: 'retired',
          timestampMs: 1_700_000_000_050n,
        }),
        entry({
          handoffId: 'blocked-out',
          senderAgentId: 'agent:remy',
          recipientAgentId: 'agent:sage',
          status: 'cancelled',
          revision: 2n,
          timestampMs: 1_700_000_000_100n,
        }),
        entry({
          handoffId: 'spoke-in',
          senderAgentId: 'agent:quinn',
          recipientAgentId: 'agent:remy',
          status: 'paused',
          revision: 3n,
          timestampMs: 1_700_000_000_010n,
        }),
      ],
    }),
  );

  selectMember('agent:remy');

  const observed = screen.getByRole('list', { name: 'Routes for selected member' });
  expect(within(observed).getAllByRole('listitem')).toHaveLength(2);

  expect(within(observed).getByText('Blocked by saved routes')).toBeVisible();
  expect(within(observed).getByText('Allowed by saved routes')).toBeVisible();
  expect(within(observed).getAllByText('1 incoming')).toHaveLength(2);
  expect(within(observed).getByText('1 outgoing')).toBeVisible();

  fireEvent.click(screen.getByRole('button', { name: 'Open latest incoming from agent:sage' }));
  expect(onSelect).toHaveBeenCalledExactlyOnceWith('blocked-in');
  onSelect.mockClear();
  fireEvent.click(screen.getByRole('button', { name: 'Open latest outgoing to agent:sage' }));
  expect(onSelect).toHaveBeenCalledExactlyOnceWith('blocked-out');
  expect(screen.queryByText(/msg-private/)).toBeNull();
});

it('opens the latest incoming history with the keyboard', async () => {
  const user = userEvent.setup();
  const onSelect = vi.fn();
  render(page({ onSelect, entries: [entry()] }));
  selectMember('agent:remy');
  screen.getByRole('button', { name: 'Open latest incoming from agent:quinn' }).focus();
  await user.keyboard('{Enter}');
  expect(onSelect).toHaveBeenCalledExactlyOnceWith('handoff-1');
});

it('limits all peers together to six rows and resets pagination on focus and roster changes', () => {
  const memberIds = ['agent:quinn', 'agent:remy', ...Array.from({ length: 7 }, (_, i) => 'agent:a' + i)];
  const view = render(page({ memberIds, entries: [entry()] }));
  selectMember('agent:quinn');
  expect(screen.getAllByRole('listitem')).toHaveLength(6);
  expect(screen.getAllByText('No handoffs on this page')).toHaveLength(5);
  fireEvent.click(screen.getByRole('button', { name: 'Next members' }));
  expect(screen.getAllByRole('listitem')).toHaveLength(2);
  expect(screen.getByRole('button', { name: 'Next members' })).toBeDisabled();
  selectMember('agent:remy');
  expect(screen.getByRole('button', { name: 'Previous members' })).toBeDisabled();
  view.rerender(page({ memberIds: memberIds.slice(1), entries: [entry()] }));
  expect(screen.getByLabelText('Team member')).toHaveValue('');
  expect(screen.queryByRole('list')).toBeNull();
  selectMember('agent:remy');
  expect(screen.queryByText('agent:quinn')).toBeNull();
  view.rerender(page({ memberIds: memberIds.slice(2), entries: [entry()] }));
  expect(screen.getByLabelText('Team member')).toHaveValue('');
  expect(screen.queryByRole('list')).toBeNull();
});
