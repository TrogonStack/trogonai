import { Code, ConnectError } from '@connectrpc/connect';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';

import { AgentGrantInspection, grantInspectionRefresh } from './agent-grant-inspection';
import type { RoleGrantClient, RoleGrantRead, RoleGrantRef } from './role-grant-client';

const maxTimer = 2_147_483_647;
const projectId = 'shop.eu';
const teamId = 'checkout.*';
const agentRevision = 9007199254740993n;
const grantRevision = 9007199254740993n;
const expiresAtMs = 4_102_444_800_000n;
const observedAtMs = 1_704_067_200_000n;
const pollMs = 40;

function scope(overrides: Partial<RoleGrantRef> = {}): RoleGrantRef {
  return {
    projectId,
    teamId,
    agentId: 'agent:remy',
    agentRevision,
    ...overrides,
  };
}

function grant(overrides: Partial<RoleGrantRead> = {}): RoleGrantRead {
  return {
    agentId: 'agent:remy',
    agentRevision,
    revision: grantRevision,
    roles: ['author', 'reviewer'],
    capabilities: ['verify', 'ship'],
    claimCapacity: 8n,
    expiresAtMs,
    ...overrides,
  };
}

function mockClient(partial: Partial<RoleGrantClient> = {}): RoleGrantClient {
  return {
    getRoleGrant: vi.fn(async () => grant()),
    reduceRoleGrant: vi.fn(async () => grant()),
    revokeRoleGrant: vi.fn(async (input) => ({ revision: input.expectedRevision })),
    ...partial,
  };
}

function page(
  {
    client = mockClient(),
    tag = 'current',
    current = scope(),
    onUnauthenticated = vi.fn(),
  }: {
    client?: RoleGrantClient;
    tag?: string;
    current?: RoleGrantRef;
    onUnauthenticated?: () => void;
  } = {},
  queries = new QueryClient(),
) {
  return (
    <QueryClientProvider client={queries}>
      <AgentGrantInspection tag={tag} scope={current} client={client} onUnauthenticated={onUnauthenticated} />
    </QueryClientProvider>
  );
}

afterEach(() => {
  grantInspectionRefresh.intervalMs = 5_000;
  vi.restoreAllMocks();
  vi.useRealTimers();
  expect(window.localStorage.length).toBe(0);
  expect(window.sessionStorage.length).toBe(0);
});

it('loads the scoped grant on demand and labels granted terms apart from advertised worker terms', async () => {
  const client = mockClient();
  render(page({ client }));
  await waitFor(() =>
    expect(client.getRoleGrant).toHaveBeenCalledWith(
      expect.objectContaining({
        projectId,
        teamId,
        agentId: 'agent:remy',
        agentRevision,
        signal: expect.any(AbortSignal),
      }),
    ),
  );
  const detail = within(await screen.findByRole('region', { name: 'Role grant details' }));
  expect(detail.getByText('Role grant details')).toBeVisible();
  expect(await detail.findByText('Granted roles')).toBeVisible();
  expect(detail.getByRole('list', { name: 'Granted roles' })).toHaveTextContent('author');
  expect(detail.getByRole('list', { name: 'Granted roles' })).toHaveTextContent('reviewer');
  expect(detail.getByText('Granted capabilities')).toBeVisible();
  expect(detail.getByRole('list', { name: 'Granted capabilities' })).toHaveTextContent('verify');
  expect(detail.getByText('Grant revision')).toBeVisible();
  expect(detail.getByText(grantRevision.toString())).toBeVisible();
  expect(detail.getByText('Claim capacity')).toBeVisible();
  expect(detail.getByText('8')).toBeVisible();
  expect(detail.getByText('Grant expires')).toBeVisible();
  expect(detail.queryByText(/Advertised/)).toBeNull();
  expect(detail.queryByText(/Max budget/)).toBeNull();
});

it('hides previous grant details while a refresh is pending', async () => {
  let release!: (value: RoleGrantRead) => void;
  const held = new Promise<RoleGrantRead>((resolve) => {
    release = resolve;
  });
  const client = mockClient({
    getRoleGrant: vi
      .fn()
      .mockResolvedValueOnce(grant())
      .mockReturnValueOnce(held)
      .mockResolvedValue(grant({ revision: grantRevision + 1n, roles: ['author'] })),
  });
  render(page({ client }));
  await screen.findByText('author');
  fireEvent.click(screen.getByRole('button', { name: 'Refresh grant' }));
  expect(await screen.findByRole('status')).toHaveTextContent('Loading role grant');
  expect(screen.queryByRole('list', { name: 'Granted roles' })).toBeNull();
  expect(screen.queryByText('Grant revision')).toBeNull();
  release(grant({ revision: grantRevision + 1n, roles: ['author'] }));
  expect(await screen.findByText((grantRevision + 1n).toString())).toBeVisible();
  expect(screen.getByRole('list', { name: 'Granted roles' })).toHaveTextContent('author');
  expect(screen.queryByText('reviewer')).toBeNull();
});

it('refreshes reserved units and keeps an exact zero distinct from unavailable', async () => {
  const client = mockClient({
    getRoleGrant: vi
      .fn()
      .mockResolvedValueOnce(
        grant({
          claimCapacity: 8n,
          reservations: { reservedClaimBudget: 3n, observedAtMs },
        }),
      )
      .mockResolvedValueOnce(
        grant({
          claimCapacity: 0n,
          reservations: { reservedClaimBudget: 0n, observedAtMs },
        }),
      )
      .mockResolvedValueOnce(grant({ claimCapacity: 4n })),
  });
  render(page({ client }));
  expect(await screen.findByLabelText('Active claim reservations')).toHaveTextContent('3 of 8 units reserved');
  expect(screen.getByLabelText('Active claim reservations')).toHaveTextContent('5 remaining');
  expect(screen.getByLabelText('Active claim reservations')).toHaveTextContent('as of 2024-01-01T00:00:00.000Z');

  fireEvent.click(screen.getByRole('button', { name: 'Refresh grant' }));
  expect(await screen.findByLabelText('Active claim reservations')).toHaveTextContent('0 of 0 units reserved');
  expect(screen.getByLabelText('Active claim reservations')).toHaveTextContent('0 remaining');
  expect(screen.getByLabelText('Active claim reservations')).not.toHaveTextContent('unavailable');

  fireEvent.click(screen.getByRole('button', { name: 'Refresh grant' }));
  expect(await screen.findByLabelText('Active claim reservations')).toHaveTextContent(
    'Claim reservations are unavailable right now',
  );
  expect(screen.getByLabelText('Active claim reservations')).not.toHaveTextContent('0 of');
});

it('clears reservation observation when refresh is denied', async () => {
  const client = mockClient({
    getRoleGrant: vi
      .fn()
      .mockResolvedValueOnce(
        grant({
          reservations: { reservedClaimBudget: 2n, observedAtMs },
        }),
      )
      .mockRejectedValueOnce(new ConnectError('denied', Code.PermissionDenied)),
  });
  render(page({ client }));
  expect(await screen.findByLabelText('Active claim reservations')).toHaveTextContent('2 of 8 units reserved');
  fireEvent.click(screen.getByRole('button', { name: 'Refresh grant' }));
  expect(await screen.findByRole('alert')).toHaveTextContent('do not have access');
  expect(screen.queryByLabelText('Active claim reservations')).toBeNull();
  expect(screen.queryByText('Claim capacity')).toBeNull();
});

it('clears grant details when the inspected Agent revision changes', async () => {
  const queries = new QueryClient();
  const client = mockClient({
    getRoleGrant: vi.fn(async (input) =>
      grant({
        agentId: input.agentId,
        agentRevision: input.agentRevision,
        revision: input.agentRevision,
        roles: input.agentId === 'agent:remy' ? ['author'] : ['reviewer'],
      }),
    ),
  });
  const view = render(page({ client }, queries));
  expect(await screen.findByRole('list', { name: 'Granted roles' })).toHaveTextContent('author');
  expect(vi.mocked(client.getRoleGrant).mock.calls.length).toBeGreaterThanOrEqual(1);

  view.rerender(page({ client, current: scope({ agentId: 'agent:sage', agentRevision: 2n }) }, queries));
  expect(await screen.findByRole('status')).toHaveTextContent('Loading role grant');
  expect(screen.queryByText('author')).toBeNull();
  expect(await screen.findByRole('list', { name: 'Granted roles' })).toHaveTextContent('reviewer');
  expect(screen.getByText('Agent revision 2')).toBeVisible();
  expect(client.getRoleGrant).toHaveBeenCalledWith(
    expect.objectContaining({ agentId: 'agent:sage', agentRevision: 2n }),
  );
});

it('hides grant fields when the response identity does not match the inspected scope', async () => {
  const client = mockClient({
    getRoleGrant: vi.fn(async () => grant({ agentId: 'agent:other', agentRevision: 7n })),
  });
  render(page({ client }));
  expect(await screen.findByRole('alert')).toHaveTextContent('could not be verified');
  expect(screen.queryByRole('list', { name: 'Granted roles' })).toBeNull();
  expect(screen.queryByText('Grant revision')).toBeNull();
});

it('hides grant fields after local expiry and clears the bounded timer on unmount', async () => {
  grantInspectionRefresh.intervalMs = 60_000;
  vi.useFakeTimers();
  const setTimeoutSpy = vi.spyOn(globalThis, 'setTimeout');
  const clearTimeoutSpy = vi.spyOn(globalThis, 'clearTimeout');
  const deadline = Date.now() + 30_000;
  const client = mockClient({
    getRoleGrant: vi.fn(async () => grant({ expiresAtMs: BigInt(deadline) })),
  });
  const view = render(page({ client }));
  await act(async () => {
    await vi.advanceTimersByTimeAsync(1);
  });
  expect(screen.getByRole('list', { name: 'Granted roles' })).toBeVisible();

  await act(async () => {
    await vi.advanceTimersByTimeAsync(deadline - Date.now() - 1);
  });
  expect(screen.getByRole('list', { name: 'Granted roles' })).toBeVisible();

  await act(async () => {
    await vi.advanceTimersByTimeAsync(1);
  });
  expect(screen.getByRole('status')).toHaveTextContent('This role grant expired');
  expect(screen.queryByRole('list', { name: 'Granted roles' })).toBeNull();
  expect(screen.queryByText('Grant revision')).toBeNull();

  view.unmount();
  expect(clearTimeoutSpy).toHaveBeenCalled();

  setTimeoutSpy.mockClear();
  clearTimeoutSpy.mockClear();
  const longClient = mockClient({
    getRoleGrant: vi.fn(async () => grant({ expiresAtMs: BigInt(Date.now() + 30 * 24 * 60 * 60 * 1000) })),
  });
  const long = render(page({ client: longClient }));
  await act(async () => {
    await vi.advanceTimersByTimeAsync(1);
  });
  expect(screen.getByRole('list', { name: 'Granted roles' })).toBeVisible();
  const delay = setTimeoutSpy.mock.calls
    .map((call) => call[1])
    .find((value) => typeof value === 'number' && value === maxTimer);
  expect(delay).toBe(maxTimer);
  long.unmount();
  expect(clearTimeoutSpy).toHaveBeenCalled();
});

it('fails closed on denial and signs out without leaving grant details', async () => {
  const signedOut = vi.fn();
  const denied = mockClient({
    getRoleGrant: vi.fn(async () => {
      throw new ConnectError('denied', Code.PermissionDenied);
    }),
  });
  const deniedView = render(page({ client: denied }));
  expect(await screen.findByRole('alert')).toHaveTextContent('do not have access');
  expect(screen.queryByRole('list', { name: 'Granted roles' })).toBeNull();
  expect(screen.queryByText('Grant revision')).toBeNull();
  deniedView.unmount();

  const client = mockClient({
    getRoleGrant: vi.fn(async () => {
      throw new ConnectError('gone', Code.Unauthenticated);
    }),
  });
  render(page({ client, onUnauthenticated: signedOut }));
  await waitFor(() => expect(signedOut).toHaveBeenCalledOnce());
  expect(screen.queryByRole('region', { name: 'Role grant details' })).toBeNull();
});

it('aborts an in-flight grant read on unmount', async () => {
  let signal: AbortSignal | undefined;
  const held = new Promise<RoleGrantRead>(() => undefined);
  const client = mockClient({
    getRoleGrant: vi.fn(async (input) => {
      signal = input.signal;
      return held;
    }),
  });
  const view = render(page({ client }));
  await waitFor(() => expect(client.getRoleGrant).toHaveBeenCalled());
  expect(signal).toBeDefined();
  expect(signal!.aborted).toBe(false);
  view.unmount();
  await waitFor(() => expect(signal!.aborted).toBe(true));
});

it('polls while visible and stops after the page is hidden', async () => {
  grantInspectionRefresh.intervalMs = pollMs;
  const visibility = vi.spyOn(document, 'visibilityState', 'get').mockReturnValue('visible');
  const client = mockClient({
    getRoleGrant: vi
      .fn()
      .mockResolvedValueOnce(grant())
      .mockResolvedValue(grant({ revision: grantRevision + 1n, roles: ['author'] })),
  });
  render(page({ client }));
  await screen.findByText('author');
  await waitFor(() => expect(vi.mocked(client.getRoleGrant).mock.calls.length).toBeGreaterThanOrEqual(2));
  expect(await screen.findByText((grantRevision + 1n).toString())).toBeVisible();

  const callsWhileVisible = vi.mocked(client.getRoleGrant).mock.calls.length;
  visibility.mockReturnValue('hidden');
  fireEvent(document, new Event('visibilitychange'));
  await act(() => new Promise((resolve) => setTimeout(resolve, pollMs * 3)));
  expect(client.getRoleGrant).toHaveBeenCalledTimes(callsWhileVisible);
});

it('expires a Team policy while the selected Agent grant remains live', async () => {
  vi.useFakeTimers();
  const deadline = Date.now() + 1_000;
  const client = mockClient({
    getRoleGrant: vi.fn(async () =>
      grant({
        reservations: { reservedClaimBudget: 2n, observedAtMs },
        workUsage: {
          policyRevision: 17n,
          expiresAtMs: BigInt(deadline),
          reservedUnits: 6n,
          unitLimit: 8n,
          activeClaims: 2n,
          claimLimit: 2n,
          completedUnits: 4n,
          cumulativeLimit: 10n,
          outstandingDelegations: 1n,
          delegationLimit: 3n,
        },
      }),
    ),
  });
  render(page({ client }));
  await act(async () => {
    await vi.advanceTimersByTimeAsync(1);
  });
  const limits = () => screen.getByLabelText('Shared Team limits');
  expect(limits()).toHaveTextContent('policy revision 17');
  expect(limits()).toHaveTextContent('Concurrent claims 2 of 2 · at ceiling');
  await act(async () => {
    await vi.advanceTimersByTimeAsync(deadline - Date.now());
  });
  expect(limits()).toHaveTextContent('Team policy expired');
  expect(limits()).not.toHaveTextContent('policy revision 17');
  expect(screen.getByLabelText('Active claim reservations')).toHaveTextContent('2 of 8 units reserved');
});
