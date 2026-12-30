import { Code, ConnectError } from '@connectrpc/connect';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { act, fireEvent, render, screen, within } from '@testing-library/react';
import type { ReactElement } from 'react';
import { afterEach, expect, it, vi } from 'vitest';

import type { AgentPresence } from './activity-client';
import { AgentPresenceList } from './agent-presence';
import type { RoleGrantClient } from './role-grant-client';

const maxTimer = 2_147_483_647;

function presence(overrides: Partial<AgentPresence> = {}): AgentPresence {
  return {
    agentId: 'agent:sol',
    agentRevision: 9007199254740993n,
    availability: 'ready',
    condition: '',
    deliveryCapability: 'on_user_prompt',
    expiresAtMs: BigInt(Date.now() + 60_000),
    ...overrides,
  };
}

function grants(memberIds?: readonly string[]) {
  const client: RoleGrantClient = {
    getRoleGrant: vi.fn(async () => {
      throw new ConnectError('denied', Code.PermissionDenied);
    }),
    reduceRoleGrant: vi.fn(async () => {
      throw new ConnectError('denied', Code.PermissionDenied);
    }),
    revokeRoleGrant: vi.fn(async () => {
      throw new ConnectError('denied', Code.PermissionDenied);
    }),
  };
  return {
    tag: 'current',
    projectId: 'shop.eu',
    teamId: 'checkout.*',
    client,
    memberIds,
    onUnauthenticated: vi.fn(),
  };
}

function mount(ui: ReactElement) {
  const client = new QueryClient();
  const view = render(<QueryClientProvider client={client}>{ui}</QueryClientProvider>);
  return {
    ...view,
    rerenderPresence(next: ReactElement) {
      view.rerender(<QueryClientProvider client={client}>{next}</QueryClientProvider>);
    },
  };
}

afterEach(() => {
  vi.useRealTimers();
  vi.restoreAllMocks();
});

it('renders nothing when the agent list is empty', () => {
  const { container } = render(<AgentPresenceList agents={[]} />);
  expect(container).toBeEmptyDOMElement();
});

it('shows only real IDs with pinned revision and human-readable live fields', () => {
  render(
    <AgentPresenceList
      agents={[
        presence({
          agentId: 'agent:sol',
          agentRevision: 9007199254740993n,
          availability: 'busy',
          condition: 'rate_limit',
          deliveryCapability: 'autonomous_idle_wake',
        }),
        presence({ agentId: '', availability: 'ready' }),
        presence({ agentId: '   ', availability: 'ready' }),
        presence({
          agentId: 'agent:kit',
          agentRevision: 17n,
          availability: 'offline',
          condition: '',
          deliveryCapability: '',
          expiresAtMs: 0n,
        }),
      ]}
    />,
  );
  const list = screen.getByRole('list', { name: 'Agent presence' });
  expect(within(list).getByText('agent:sol')).toBeVisible();
  expect(within(list).getByText('Revision 9007199254740993')).toBeVisible();
  expect(within(list).getByText('Busy')).toBeVisible();
  expect(within(list).getByText('Rate limit')).toBeVisible();
  expect(within(list).getByText('Autonomous idle wake')).toBeVisible();
  expect(within(list).getByText('agent:kit')).toBeVisible();
  expect(within(list).getByText('Revision 17')).toBeVisible();
  expect(within(list).getAllByText('Offline')).toHaveLength(1);
  expect(within(list).queryByText('On user prompt')).toBeNull();
  expect(list.querySelectorAll('li')).toHaveLength(2);
});

it('distinguishes offline agents from live ones', () => {
  render(
    <AgentPresenceList
      agents={[
        presence({ agentId: 'agent:sol', availability: 'ready' }),
        presence({
          agentId: 'agent:kit',
          availability: 'offline',
          deliveryCapability: '',
          expiresAtMs: 0n,
        }),
      ]}
    />,
  );
  const offline = screen.getByText('Offline');
  expect(offline).toHaveClass('text-danger-ink');
  expect(screen.getByText('Ready')).not.toHaveClass('text-danger-ink');
});

it('labels private role workers apart from autonomous wake, prompt-only and offline', () => {
  render(
    <AgentPresenceList
      agents={[
        presence({
          agentId: 'agent:sol',
          deliveryCapability: 'private_role_worker',
        }),
        presence({
          agentId: 'agent:kit',
          agentRevision: 2n,
          deliveryCapability: 'autonomous_idle_wake',
        }),
        presence({
          agentId: 'agent:remy',
          agentRevision: 3n,
          deliveryCapability: 'on_user_prompt',
        }),
        presence({
          agentId: 'agent:sage',
          agentRevision: 4n,
          availability: 'offline',
          deliveryCapability: '',
          expiresAtMs: 0n,
        }),
      ]}
    />,
  );
  const list = screen.getByRole('list', { name: 'Agent presence' });
  expect(within(list).getByText('Private role worker')).toBeVisible();
  expect(within(list).getByText('Autonomous idle wake')).toBeVisible();
  expect(within(list).getByText('On user prompt')).toBeVisible();
  expect(within(list).getByText('Offline')).toBeVisible();
  expect(list.querySelectorAll('li')).toHaveLength(4);
});

it('clears the private role worker badge when presence expires locally', async () => {
  vi.useFakeTimers();
  const expiresAtMs = BigInt(Date.now() + 2_000);
  render(
    <AgentPresenceList
      agents={[
        presence({
          availability: 'ready',
          deliveryCapability: 'private_role_worker',
          expiresAtMs,
        }),
      ]}
    />,
  );
  expect(screen.getByText('Private role worker')).toBeVisible();
  expect(screen.getByText('Ready')).toBeVisible();

  await act(async () => {
    await vi.advanceTimersByTimeAsync(2_000);
  });
  expect(screen.getByText('Offline')).toBeVisible();
  expect(screen.queryByText('Private role worker')).toBeNull();
  expect(screen.queryByText('Ready')).toBeNull();
});

it('shows advertised role and maximum budget only for a live private role worker', () => {
  const longRole = `reviewer:${'ن'.repeat(40)}`;
  render(
    <AgentPresenceList
      agents={[
        presence({
          agentId: 'agent:sol',
          deliveryCapability: 'private_role_worker',
          privateRoleId: longRole,
          privateMaxBudget: 9007199254740995n,
        }),
        presence({
          agentId: 'agent:kit',
          agentRevision: 2n,
          deliveryCapability: 'on_user_prompt',
        }),
        presence({
          agentId: 'agent:remy',
          agentRevision: 3n,
          deliveryCapability: 'private_role_worker',
        }),
        presence({
          agentId: 'agent:sage',
          agentRevision: 4n,
          availability: 'offline',
          deliveryCapability: '',
          expiresAtMs: 0n,
          privateRoleId: 'stale-role',
          privateMaxBudget: 9n,
        }),
      ]}
    />,
  );
  const list = screen.getByRole('list', { name: 'Agent presence' });
  const role = within(list).getByLabelText('Advertised role');
  const budget = within(list).getByLabelText('Advertised maximum budget');
  expect(role).toBeVisible();
  expect(role).toHaveTextContent(`Advertised role ${longRole}`);
  expect(role.querySelector('bdi')?.tagName).toBe('BDI');
  expect(role.className).toMatch(/wrap-anywhere/);
  expect(budget).toBeVisible();
  expect(budget).toHaveTextContent('Max budget 9007199254740995');
  expect(budget.textContent).not.toMatch(/grant|reserv/i);
  expect(within(list).queryAllByLabelText('Advertised role')).toHaveLength(1);
  expect(within(list).queryByText('stale-role')).toBeNull();
});

it('clears advertised terms when the private role worker expires locally', async () => {
  vi.useFakeTimers();
  const expiresAtMs = BigInt(Date.now() + 2_000);
  render(
    <AgentPresenceList
      agents={[
        presence({
          availability: 'ready',
          deliveryCapability: 'private_role_worker',
          privateRoleId: 'builder',
          privateMaxBudget: 3n,
          expiresAtMs,
        }),
      ]}
    />,
  );
  expect(screen.getByLabelText('Advertised role')).toHaveTextContent('Advertised role builder');
  expect(screen.getByLabelText('Advertised maximum budget')).toHaveTextContent('Max budget 3');

  await act(async () => {
    await vi.advanceTimersByTimeAsync(2_000);
  });
  expect(screen.getByText('Offline')).toBeVisible();
  expect(screen.queryByLabelText('Advertised role')).toBeNull();
  expect(screen.queryByLabelText('Advertised maximum budget')).toBeNull();
  expect(screen.queryByText('builder')).toBeNull();
});

it('drops advertised terms when the observation switches away from a live private role worker', () => {
  const withTerms = presence({
    deliveryCapability: 'private_role_worker',
    privateRoleId: 'builder',
    privateMaxBudget: 3n,
  });
  const { rerender } = render(<AgentPresenceList agents={[withTerms]} />);
  expect(screen.getByLabelText('Advertised role')).toHaveTextContent('Advertised role builder');
  expect(screen.getByLabelText('Advertised maximum budget')).toHaveTextContent('Max budget 3');

  rerender(
    <AgentPresenceList
      agents={[
        presence({
          agentId: 'agent:sol',
          agentRevision: 9007199254740994n,
          deliveryCapability: 'autonomous_idle_wake',
          expiresAtMs: BigInt(Date.now() + 120_000),
        }),
      ]}
    />,
  );
  expect(screen.getByText('Autonomous idle wake')).toBeVisible();
  expect(screen.queryByLabelText('Advertised role')).toBeNull();
  expect(screen.queryByLabelText('Advertised maximum budget')).toBeNull();
  expect(screen.queryByText('builder')).toBeNull();
});

it('drops stale live status and clears wake and condition when the lease expires locally', async () => {
  vi.useFakeTimers();
  const expiresAtMs = BigInt(Date.now() + 5_000);
  render(
    <AgentPresenceList
      agents={[
        presence({
          availability: 'blocked',
          condition: 'approval',
          deliveryCapability: 'autonomous_idle_wake',
          expiresAtMs,
        }),
      ]}
    />,
  );
  const list = screen.getByRole('list', { name: 'Agent presence' });
  expect(within(list).getByText('Blocked')).toBeVisible();
  expect(within(list).getByText('Waiting for approval')).toBeVisible();
  expect(within(list).getByText('Autonomous idle wake')).toBeVisible();

  await act(async () => {
    await vi.advanceTimersByTimeAsync(4_999);
  });
  expect(within(list).getByText('Blocked')).toBeVisible();
  expect(within(list).getByText('Waiting for approval')).toBeVisible();

  await act(async () => {
    await vi.advanceTimersByTimeAsync(1);
  });
  expect(within(list).getByText('Offline')).toBeVisible();
  expect(within(list).getByText('Offline')).toHaveClass('text-danger-ink');
  expect(within(list).getByText('Revision 9007199254740993')).toBeVisible();
  expect(within(list).getByText('agent:sol')).toBeVisible();
  expect(within(list).queryByText('Blocked')).toBeNull();
  expect(within(list).queryByText('Waiting for approval')).toBeNull();
  expect(within(list).queryByText('Autonomous idle wake')).toBeNull();
  expect(screen.queryByRole('heading', { name: 'Waiting for a person' })).toBeNull();
});

it('refreshes live fields from new props without waiting for expiry', () => {
  const first = presence({
    availability: 'ready',
    deliveryCapability: 'on_user_prompt',
    condition: '',
  });
  const { rerender } = render(<AgentPresenceList agents={[first]} />);
  expect(screen.getByText('Ready')).toBeVisible();
  expect(screen.getByText('On user prompt')).toBeVisible();

  rerender(
    <AgentPresenceList
      agents={[
        presence({
          agentId: 'agent:sol',
          agentRevision: 9007199254740994n,
          availability: 'draining',
          condition: 'budget',
          deliveryCapability: 'autonomous_idle_wake',
          expiresAtMs: BigInt(Date.now() + 120_000),
        }),
      ]}
    />,
  );
  expect(screen.getByText('Draining')).toBeVisible();
  expect(screen.getByText('Budget')).toBeVisible();
  expect(screen.getByText('Autonomous idle wake')).toBeVisible();
  expect(screen.getByText('Revision 9007199254740994')).toBeVisible();
  expect(screen.queryByText('Ready')).toBeNull();
  expect(screen.queryByText('On user prompt')).toBeNull();
});

it('clears the expiry timer on unmount and avoids intervals for long leases', async () => {
  vi.useFakeTimers();
  const setTimeoutSpy = vi.spyOn(globalThis, 'setTimeout');
  const clearTimeoutSpy = vi.spyOn(globalThis, 'clearTimeout');
  const setIntervalSpy = vi.spyOn(globalThis, 'setInterval');
  const duration = 30 * 24 * 60 * 60 * 1000;
  const { unmount } = render(
    <AgentPresenceList
      agents={[
        presence({
          availability: 'ready',
          condition: 'input',
          deliveryCapability: 'on_user_prompt',
          expiresAtMs: BigInt(Date.now() + duration),
        }),
      ]}
    />,
  );
  expect(setIntervalSpy).not.toHaveBeenCalled();
  const delay = setTimeoutSpy.mock.calls.map((call) => call[1]).find((value) => typeof value === 'number');
  expect(delay).toBe(maxTimer);

  unmount();
  expect(clearTimeoutSpy).toHaveBeenCalled();

  setTimeoutSpy.mockClear();
  clearTimeoutSpy.mockClear();
  const short = render(
    <AgentPresenceList
      agents={[
        presence({
          expiresAtMs: BigInt(Date.now() + 1_000),
          condition: 'failed',
          deliveryCapability: 'autonomous_idle_wake',
        }),
      ]}
    />,
  );
  await act(async () => {
    await vi.advanceTimersByTimeAsync(1_000);
  });
  expect(screen.getByText('Offline')).toBeVisible();
  expect(screen.queryByText('Failed')).toBeNull();
  short.unmount();
  expect(clearTimeoutSpy).toHaveBeenCalled();
});

it('labels live input and approval waits apart from delivery reviews and other conditions', () => {
  render(
    <AgentPresenceList
      agents={[
        presence({
          agentId: 'agent:sol',
          availability: 'blocked',
          condition: 'input',
        }),
        presence({
          agentId: 'agent:kit',
          agentRevision: 2n,
          availability: 'blocked',
          condition: 'approval',
        }),
        presence({
          agentId: 'agent:remy',
          agentRevision: 3n,
          condition: 'rate_limit',
        }),
      ]}
    />,
  );
  const list = screen.getByRole('list', { name: 'Agent presence' });
  expect(screen.getByRole('heading', { name: 'Waiting for a person' })).toBeVisible();
  expect(screen.getByText(/Delivery reviews are listed separately/)).toBeVisible();
  expect(screen.getByText(/Respond in the original Session/)).toBeVisible();
  expect(screen.queryByLabelText('Delivery reviews')).toBeNull();
  expect(within(list).getByText('Waiting for input')).toBeVisible();
  expect(within(list).getByText('Waiting for approval')).toBeVisible();
  expect(within(list).getByText('Rate limit')).toBeVisible();
  expect(screen.getByRole('button', { name: /Waiting for input/ })).toHaveTextContent('1');
  expect(screen.getByRole('button', { name: /Waiting for approval/ })).toHaveTextContent('1');
});

it('filters the presence list to one human wait kind and restores all agents', () => {
  render(
    <AgentPresenceList
      agents={[
        presence({
          agentId: 'agent:sol',
          availability: 'blocked',
          condition: 'input',
        }),
        presence({
          agentId: 'agent:kit',
          agentRevision: 2n,
          availability: 'blocked',
          condition: 'approval',
        }),
        presence({
          agentId: 'agent:remy',
          agentRevision: 3n,
          availability: 'ready',
        }),
      ]}
    />,
  );
  const list = () => screen.getByRole('list', { name: 'Agent presence' });
  expect(within(list()).getAllByRole('listitem')).toHaveLength(3);

  fireEvent.click(screen.getByRole('button', { name: /Waiting for input/ }));
  expect(screen.getByRole('button', { name: /Waiting for input/ })).toHaveAttribute('aria-pressed', 'true');
  expect(within(list()).getByText('agent:sol')).toBeVisible();
  expect(within(list()).queryByText('agent:kit')).toBeNull();
  expect(within(list()).queryByText('agent:remy')).toBeNull();
  expect(within(list()).getAllByRole('listitem')).toHaveLength(1);

  fireEvent.click(screen.getByRole('button', { name: /Waiting for approval/ }));
  expect(within(list()).getByText('agent:kit')).toBeVisible();
  expect(within(list()).queryByText('agent:sol')).toBeNull();
  expect(within(list()).getAllByRole('listitem')).toHaveLength(1);

  fireEvent.click(screen.getByRole('button', { name: /All Sessions/ }));
  expect(within(list()).getAllByRole('listitem')).toHaveLength(3);
});

it('clears human wait triage when the filtered wait expires locally without a refresh', async () => {
  vi.useFakeTimers();
  const expiresAtMs = BigInt(Date.now() + 2_000);
  render(
    <AgentPresenceList
      agents={[
        presence({
          agentId: 'agent:sol',
          availability: 'blocked',
          condition: 'input',
          expiresAtMs,
        }),
        presence({
          agentId: 'agent:kit',
          agentRevision: 2n,
          availability: 'ready',
          expiresAtMs: BigInt(Date.now() + 120_000),
        }),
      ]}
    />,
  );
  fireEvent.click(screen.getByRole('button', { name: /Waiting for input/ }));
  expect(within(screen.getByRole('list', { name: 'Agent presence' })).getByText('agent:sol')).toBeVisible();
  expect(screen.getByRole('heading', { name: 'Waiting for a person' })).toBeVisible();

  await act(async () => {
    await vi.advanceTimersByTimeAsync(2_000);
  });
  expect(screen.queryByRole('heading', { name: 'Waiting for a person' })).toBeNull();
  expect(screen.queryByText('Waiting for input')).toBeNull();
  expect(screen.getByText('Offline')).toBeVisible();
  expect(screen.getByText('agent:kit')).toBeVisible();
  expect(screen.getByText('Ready')).toBeVisible();
  expect(within(screen.getByRole('list', { name: 'Agent presence' })).getAllByRole('listitem')).toHaveLength(2);
});

it('drops a removed Session wait and clears a stale grant selection for that revision', () => {
  const access = grants();
  const first = presence({
    agentId: 'agent:sol',
    agentRevision: 1n,
    availability: 'blocked',
    condition: 'approval',
  });
  const second = presence({
    agentId: 'agent:sol',
    agentRevision: 2n,
    availability: 'blocked',
    condition: 'input',
  });
  const view = mount(<AgentPresenceList agents={[first, second]} grants={access} />);
  const list = () => screen.getByRole('list', { name: 'Agent presence' });
  const buttons = () => within(list()).getAllByRole('button', { name: 'Inspect grant' });
  expect(buttons()).toHaveLength(2);
  fireEvent.click(buttons()[0]!);
  expect(within(list()).getByRole('button', { name: 'Hide grant' })).toHaveAttribute('aria-expanded', 'true');
  expect(screen.getByRole('region', { name: 'Role grant details' })).toBeVisible();

  view.rerenderPresence(<AgentPresenceList agents={[second]} grants={access} />);
  expect(within(list()).getByText('Waiting for input')).toBeVisible();
  expect(within(list()).queryByText('Waiting for approval')).toBeNull();
  expect(within(list()).getByRole('button', { name: 'Inspect grant' })).toHaveAttribute('aria-expanded', 'false');
  expect(screen.queryByRole('region', { name: 'Role grant details' })).toBeNull();
});

it('resets the wait filter and grant selection on disconnect but keeps grant inspection available', () => {
  const access = grants(['agent:sol']);
  const waiting = presence({
    agentId: 'agent:sol',
    availability: 'blocked',
    condition: 'input',
  });
  const other = presence({
    agentId: 'agent:kit',
    agentRevision: 2n,
    availability: 'ready',
  });
  const view = mount(<AgentPresenceList agents={[waiting, other]} grants={access} />);
  const list = () => screen.getByRole('list', { name: 'Agent presence' });
  fireEvent.click(screen.getByRole('button', { name: /Waiting for input/ }));
  fireEvent.click(within(list()).getByRole('button', { name: 'Inspect grant' }));
  expect(within(list()).getByRole('button', { name: 'Hide grant' })).toHaveAttribute('aria-expanded', 'true');

  view.rerenderPresence(
    <AgentPresenceList
      agents={[
        presence({
          agentId: 'agent:sol',
          availability: 'offline',
          condition: '',
          deliveryCapability: '',
          expiresAtMs: 0n,
        }),
        other,
      ]}
      grants={access}
    />,
  );
  expect(screen.queryByRole('heading', { name: 'Waiting for a person' })).toBeNull();
  expect(within(list()).queryByText('Waiting for input')).toBeNull();
  expect(within(list()).getByText('Offline')).toBeVisible();
  expect(within(list()).getByRole('button', { name: 'Inspect grant' })).toHaveAttribute('aria-expanded', 'false');
  expect(screen.queryByRole('region', { name: 'Role grant details' })).toBeNull();
  fireEvent.click(within(list()).getByRole('button', { name: 'Inspect grant' }));
  expect(screen.getByRole('region', { name: 'Role grant details' })).toBeVisible();
});

it('keeps separate history warnings after lease expiry without changing grant inspection', async () => {
  vi.useFakeTimers();
  mount(
    <AgentPresenceList
      agents={[
        presence({ historyCapacity: 'low', expiresAtMs: BigInt(Date.now() + 2000) }),
        presence({ historyCapacity: 'exhausted', availability: 'offline', expiresAtMs: 0n, deliveryCapability: '' }),
        presence({ historyCapacity: 'available' }),
        presence(),
      ]}
      grants={grants()}
    />,
  );
  const list = within(screen.getByRole('list', { name: 'Agent presence' }));
  const rows = list.getAllByRole('listitem');
  expect(rows).toHaveLength(4);
  expect(list.getAllByRole('status')).toHaveLength(2);
  expect(within(rows[0]!).getByText('Ready')).toBeVisible();
  expect(within(rows[1]!).getByRole('status')).toHaveTextContent('Peer history is full');
  expect(within(rows[1]!).getByRole('status')).toHaveTextContent('New private assignments need a fresh Session');
  await act(() => vi.advanceTimersByTimeAsync(2000));
  expect(within(rows[0]!).getByText('Offline')).toBeVisible();
  expect(within(rows[0]!).getByRole('status')).toHaveTextContent('Finish pending work');
  expect(list.getAllByRole('button', { name: 'Inspect grant' })).toHaveLength(4);
});

it('hides advertised private terms on an exhausted Session while keeping heartbeat and grants', () => {
  mount(
    <AgentPresenceList
      agents={[
        presence({
          agentId: 'agent:sol',
          deliveryCapability: 'private_role_worker',
          privateRoleId: 'builder',
          privateMaxBudget: 3n,
          historyCapacity: 'exhausted',
        }),
        presence({
          agentId: 'agent:kit',
          agentRevision: 2n,
          deliveryCapability: 'private_role_worker',
          privateRoleId: 'reviewer',
          privateMaxBudget: 5n,
          historyCapacity: 'low',
        }),
        presence({
          agentId: 'agent:remy',
          agentRevision: 3n,
          deliveryCapability: 'private_role_worker',
          privateRoleId: 'scribe',
          privateMaxBudget: 7n,
        }),
        presence({
          agentId: 'agent:sage',
          agentRevision: 4n,
          availability: 'offline',
          deliveryCapability: '',
          expiresAtMs: 0n,
          historyCapacity: 'exhausted',
          privateRoleId: 'stale-role',
          privateMaxBudget: 9n,
        }),
      ]}
      grants={grants()}
    />,
  );
  const list = within(screen.getByRole('list', { name: 'Agent presence' }));
  const rows = list.getAllByRole('listitem');
  expect(rows).toHaveLength(4);

  expect(within(rows[0]!).getByText('Ready')).toBeVisible();
  expect(within(rows[0]!).getByText('Private role worker')).toBeVisible();
  expect(within(rows[0]!).getByRole('status')).toHaveTextContent('New private assignments need a fresh Session');
  expect(within(rows[0]!).queryByLabelText('Advertised role')).toBeNull();
  expect(within(rows[0]!).queryByLabelText('Advertised maximum budget')).toBeNull();
  expect(within(rows[0]!).queryByText('builder')).toBeNull();

  expect(within(rows[1]!).getByLabelText('Advertised role')).toHaveTextContent('Advertised role reviewer');
  expect(within(rows[1]!).getByLabelText('Advertised maximum budget')).toHaveTextContent('Max budget 5');
  expect(within(rows[1]!).getByRole('status')).toHaveTextContent('Finish pending work');

  expect(within(rows[2]!).getByLabelText('Advertised role')).toHaveTextContent('Advertised role scribe');
  expect(within(rows[2]!).getByLabelText('Advertised maximum budget')).toHaveTextContent('Max budget 7');
  expect(within(rows[2]!).queryByRole('status')).toBeNull();

  expect(within(rows[3]!).getByText('Offline')).toBeVisible();
  expect(within(rows[3]!).getByRole('status')).toHaveTextContent('Peer history is full');
  expect(within(rows[3]!).queryByLabelText('Advertised role')).toBeNull();
  expect(list.getAllByRole('button', { name: 'Inspect grant' })).toHaveLength(4);
});
