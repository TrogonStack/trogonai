import { act, render, screen, within } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';

import type { AgentPresence } from './activity-client';
import { AgentPresenceList } from './agent-presence';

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
  expect(screen.getByText('Blocked')).toBeVisible();
  expect(screen.getByText('Approval')).toBeVisible();
  expect(screen.getByText('Autonomous idle wake')).toBeVisible();

  await act(async () => {
    await vi.advanceTimersByTimeAsync(4_999);
  });
  expect(screen.getByText('Blocked')).toBeVisible();
  expect(screen.getByText('Approval')).toBeVisible();

  await act(async () => {
    await vi.advanceTimersByTimeAsync(1);
  });
  expect(screen.getByText('Offline')).toBeVisible();
  expect(screen.getByText('Offline')).toHaveClass('text-danger-ink');
  expect(screen.getByText('Revision 9007199254740993')).toBeVisible();
  expect(screen.getByText('agent:sol')).toBeVisible();
  expect(screen.queryByText('Blocked')).toBeNull();
  expect(screen.queryByText('Approval')).toBeNull();
  expect(screen.queryByText('Autonomous idle wake')).toBeNull();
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
