import { Code, ConnectError } from '@connectrpc/connect';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';

import type { AgentPresence } from './activity-client';
import type { DelegationBound, DelegationClient, DelegationRead } from './delegation-client';
import type { RoleGrantClient, RoleGrantRead, TeamWorkUsage } from './role-grant-client';
import { RoleGrantPanel } from './role-grant-panel';

const projectId = 'shop.eu';
const teamId = 'checkout.*';

const agentRevision = 9007199254740993n;
const grantRevision = 9007199254740993n;
const expiresAtMs = 4_102_444_800_000n;
const observedAtMs = 1_704_067_200_000n;
const policyExpiresAtMs = 4_102_448_000_000n;
const maxTimer = 2_147_483_647;

function presence(overrides: Partial<AgentPresence> = {}): AgentPresence {
  return {
    agentId: 'agent:remy',
    agentRevision,
    availability: 'ready',
    condition: '',
    deliveryCapability: 'on_user_prompt',
    expiresAtMs,
    ...overrides,
  };
}

function workUsage(overrides: Partial<TeamWorkUsage> = {}): TeamWorkUsage {
  return {
    policyRevision: 7n,
    expiresAtMs: policyExpiresAtMs,
    reservedUnits: 3n,
    unitLimit: 6n,
    activeClaims: 1n,
    claimLimit: 2n,
    completedUnits: 4n,
    cumulativeLimit: 10n,
    outstandingDelegations: 1n,
    delegationLimit: 2n,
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
    reduceRoleGrant: vi.fn(async (input) =>
      grant({
        revision: input.expectedRevision + 1n,
        roles: [...input.roles].sort(),
        capabilities: [...input.capabilities].sort(),
        claimCapacity: input.claimCapacity,
        expiresAtMs: input.expiresAtMs,
        agentId: input.agentId,
        agentRevision: input.agentRevision,
      }),
    ),
    revokeRoleGrant: vi.fn(async (input) => ({ revision: input.expectedRevision })),
    ...partial,
  };
}

function operatorBound(overrides: Partial<DelegationBound> = {}): DelegationBound {
  return {
    roles: ['author', 'reviewer'],
    capabilities: ['verify'],
    claimCapacity: 3n,
    expiresAtMs: expiresAtMs + 1_000n,
    ...overrides,
  };
}

function operatorRead(overrides: Partial<DelegationRead> = {}): DelegationRead {
  return {
    policyRevision: 9n,
    closed: false,
    canModifyGrant: true,
    observedAtMs,
    ceiling: operatorBound({ claimCapacity: 8n, expiresAtMs: expiresAtMs + 2_000n }),
    grant: operatorBound(),
    ...overrides,
  };
}

function mockDelegations(partial: Partial<DelegationClient> = {}): DelegationClient {
  return {
    getDelegation: vi.fn(async () => operatorRead()),
    grantDelegation: vi.fn(async () => ({ policyRevision: 10n, grant: operatorBound() })),
    reduceDelegation: vi.fn(async () => ({ policyRevision: 10n, grant: operatorBound() })),
    revokeDelegation: vi.fn(async (input) => ({ policyRevision: input.expectedRevision + 1n })),
    ...partial,
  };
}

function page({
  client = mockClient(),
  delegations,
  project = projectId,
  team = teamId,
  agents = [presence(), presence({ agentId: 'agent:sage', agentRevision: 2n })],
  onUnauthenticated = vi.fn(),
  onGrantInvalidated,
}: {
  client?: RoleGrantClient;
  delegations?: DelegationClient;
  project?: string;
  team?: string;
  agents?: readonly AgentPresence[];
  onUnauthenticated?: () => void;
  onGrantInvalidated?: () => void;
} = {}) {
  return (
    <QueryClientProvider client={new QueryClient()}>
      <RoleGrantPanel
        project={project}
        teamId={team}
        tag="current"
        agents={agents}
        onUnauthenticated={onUnauthenticated}
        onGrantInvalidated={onGrantInvalidated}
        client={client}
        delegations={delegations}
      />
    </QueryClientProvider>
  );
}

async function loadRemy(
  client: RoleGrantClient = mockClient(),
  onGrantInvalidated?: () => void,
  delegations?: DelegationClient,
) {
  render(page({ client, delegations, onGrantInvalidated }));
  fireEvent.change(screen.getByLabelText('Agent revision'), {
    target: { value: JSON.stringify(['agent:remy', agentRevision.toString()]) },
  });
  fireEvent.click(screen.getByRole('button', { name: 'Load current grant' }));
  await screen.findByRole('region', { name: 'Current role grant' });
  return client;
}

afterEach(() => {
  vi.useRealTimers();
  vi.restoreAllMocks();
  expect(window.localStorage.length).toBe(0);
  expect(window.sessionStorage.length).toBe(0);
});

it('lists only current Agent revisions and loads a grant on demand', async () => {
  const client = mockClient();
  render(page({ client }));
  expect(client.getRoleGrant).not.toHaveBeenCalled();
  expect(screen.getByRole('option', { name: /agent:remy · revision 9007199254740993/ })).toBeInTheDocument();
  expect(screen.getByRole('option', { name: /agent:sage · revision 2/ })).toBeInTheDocument();
  fireEvent.change(screen.getByLabelText('Agent revision'), {
    target: { value: JSON.stringify(['agent:remy', agentRevision.toString()]) },
  });
  expect(client.getRoleGrant).not.toHaveBeenCalled();
  fireEvent.click(screen.getByRole('button', { name: 'Load current grant' }));
  const current = within(await screen.findByRole('region', { name: 'Current role grant' }));
  expect(current.getByText('Current grant')).toBeVisible();
  expect(current.getByText('agent:remy')).toBeVisible();
  expect(screen.getByRole('button', { name: 'Remove author' })).toBeVisible();
  expect(screen.getByRole('button', { name: 'Remove verify' })).toBeVisible();
  expect(screen.queryByLabelText('Observed Work limits')).toBeNull();
  expect(client.getRoleGrant).toHaveBeenCalledWith(
    expect.objectContaining({
      projectId,
      teamId,
      agentId: 'agent:remy',
      agentRevision,
    }),
  );
});

it('shows observed Work overlap against a live operator grant for the same revision', async () => {
  const delegations = mockDelegations();
  await loadRemy(mockClient(), undefined, delegations);
  const overlap = within(await screen.findByLabelText('Observed Work limits'));
  expect(overlap.getByText(/Shared roles author, reviewer/)).toBeVisible();
  expect(overlap.getByText(/Shared capabilities verify/)).toBeVisible();
  expect(overlap.getByText(/Claim capacity limit 3/)).toBeVisible();
  expect(overlap.getByText(/host checks both grants again/)).toBeVisible();
  expect(delegations.getDelegation).toHaveBeenCalledWith(
    expect.objectContaining({
      projectId,
      teamId,
      agentId: 'agent:remy',
      agentRevision,
    }),
  );
});

it('does not invent operator authority when independent approval has no live grant', async () => {
  const delegations = mockDelegations({
    getDelegation: vi.fn(async () => operatorRead({ grant: undefined })),
  });
  await loadRemy(mockClient(), undefined, delegations);
  expect(await screen.findByText(/No live operator grant/)).toBeVisible();
  expect(screen.queryByLabelText('Observed Work limits')).toBeNull();
});

it('requires confirmation before reducing and binds the exact grant revision', async () => {
  const client = mockClient({
    getRoleGrant: vi
      .fn()
      .mockResolvedValueOnce(grant())
      .mockResolvedValueOnce(grant({ revision: grantRevision + 1n, roles: ['author'], claimCapacity: 3n })),
  });
  await loadRemy(client);
  fireEvent.click(screen.getByRole('button', { name: 'Remove reviewer' }));
  fireEvent.change(screen.getByLabelText('Claim capacity'), { target: { value: '3' } });
  fireEvent.click(screen.getByRole('button', { name: 'Review reduction' }));
  const dialog = within(await screen.findByRole('dialog'));
  expect(dialog.getByText(/Grant revision 9007199254740993/)).toBeVisible();
  expect(client.reduceRoleGrant).not.toHaveBeenCalled();
  fireEvent.click(dialog.getByRole('button', { name: 'Confirm reduce' }));
  await waitFor(() => expect(client.reduceRoleGrant).toHaveBeenCalledTimes(1));
  expect(client.reduceRoleGrant).toHaveBeenCalledWith(
    expect.objectContaining({
      projectId,
      teamId,
      agentId: 'agent:remy',
      agentRevision,
      expectedRevision: grantRevision,
      roles: ['author'],
      capabilities: ['verify', 'ship'],
      claimCapacity: 3n,
      expiresAtMs,
    }),
  );
  expect(await screen.findByText('Revision 9007199254740994')).toBeVisible();
});

it('requires clear confirmation before revoke', async () => {
  const client = mockClient();
  await loadRemy(client);
  fireEvent.click(screen.getByRole('button', { name: 'Revoke grant' }));
  const dialog = within(await screen.findByRole('dialog'));
  expect(dialog.getByText(/Revoke removes every role/)).toBeVisible();
  expect(client.revokeRoleGrant).not.toHaveBeenCalled();
  fireEvent.click(dialog.getByRole('button', { name: 'Confirm revoke' }));
  await waitFor(() => expect(client.revokeRoleGrant).toHaveBeenCalledTimes(1));
  expect(client.revokeRoleGrant).toHaveBeenCalledWith(
    expect.objectContaining({
      agentId: 'agent:remy',
      agentRevision,
      expectedRevision: grantRevision,
    }),
  );
  expect(await screen.findByText(/Revoked grant revision 9007199254740993/)).toBeVisible();
  expect(screen.queryByRole('region', { name: 'Current role grant' })).toBeNull();
});

it('reloads on conflict and clears the confirm dialog', async () => {
  const client = mockClient({
    getRoleGrant: vi
      .fn()
      .mockResolvedValueOnce(grant())
      .mockResolvedValueOnce(grant({ revision: 9007199254740997n, roles: ['author'], claimCapacity: 2n })),
    reduceRoleGrant: vi.fn(async () => {
      throw new ConnectError('conflict', Code.Aborted);
    }),
  });
  await loadRemy(client);
  fireEvent.click(screen.getByRole('button', { name: 'Remove ship' }));
  fireEvent.click(screen.getByRole('button', { name: 'Review reduction' }));
  fireEvent.click(within(await screen.findByRole('dialog')).getByRole('button', { name: 'Confirm reduce' }));
  await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
  expect(await screen.findByText('Revision 9007199254740997')).toBeVisible();
  expect(client.getRoleGrant).toHaveBeenCalledTimes(2);
  expect(screen.getByRole('alert')).toHaveTextContent('role grant changed');
});

it('fails closed on access loss and signs out when unauthenticated', async () => {
  const signedOut = vi.fn();
  const client = mockClient({
    getRoleGrant: vi.fn(async () => {
      throw new ConnectError('gone', Code.Unauthenticated);
    }),
  });
  render(page({ client, onUnauthenticated: signedOut }));
  fireEvent.change(screen.getByLabelText('Agent revision'), {
    target: { value: JSON.stringify(['agent:remy', agentRevision.toString()]) },
  });
  fireEvent.click(screen.getByRole('button', { name: 'Load current grant' }));
  await waitFor(() => expect(signedOut).toHaveBeenCalledOnce());
  expect(screen.queryByRole('region', { name: 'Current role grant' })).toBeNull();
});

it('fails closed when permission is denied after load', async () => {
  const client = mockClient({
    getRoleGrant: vi.fn(async () => {
      throw new ConnectError('denied', Code.PermissionDenied);
    }),
  });
  render(page({ client }));
  fireEvent.change(screen.getByLabelText('Agent revision'), {
    target: { value: JSON.stringify(['agent:remy', agentRevision.toString()]) },
  });
  fireEvent.click(screen.getByRole('button', { name: 'Load current grant' }));
  expect(await screen.findByRole('alert')).toHaveTextContent('do not have access');
  expect(screen.queryByRole('button', { name: 'Review reduction' })).toBeNull();
});

it('clears a stale loaded grant when the Agent leaves the listed revisions', async () => {
  const client = mockClient();
  const view = render(page({ client }));
  fireEvent.change(screen.getByLabelText('Agent revision'), {
    target: { value: JSON.stringify(['agent:remy', agentRevision.toString()]) },
  });
  fireEvent.click(screen.getByRole('button', { name: 'Load current grant' }));
  await screen.findByRole('region', { name: 'Current role grant' });
  view.rerender(page({ client, agents: [presence({ agentId: 'agent:sage', agentRevision: 2n })] }));
  expect(screen.queryByRole('region', { name: 'Current role grant' })).toBeNull();
  expect(screen.getByLabelText('Agent revision')).toHaveValue('');
  expect(screen.getByRole('button', { name: 'Load current grant' })).toBeDisabled();
});

it('does not offer reduce when capacity would increase', async () => {
  const client = mockClient();
  await loadRemy(client);
  fireEvent.change(screen.getByLabelText('Claim capacity'), { target: { value: '9' } });
  expect(screen.getByRole('button', { name: 'Review reduction' })).toBeDisabled();
  expect(client.reduceRoleGrant).not.toHaveBeenCalled();
});

it('does not offer reduce after every role is removed', async () => {
  const client = mockClient();
  await loadRemy(client);
  fireEvent.click(screen.getByRole('button', { name: 'Remove author' }));
  fireEvent.click(screen.getByRole('button', { name: 'Remove reviewer' }));
  expect(screen.getByText(/No roles remain/)).toBeVisible();
  expect(screen.getByRole('button', { name: 'Review reduction' })).toBeDisabled();
  expect(client.reduceRoleGrant).not.toHaveBeenCalled();
});

it('clears the editor when reduce loses access', async () => {
  const signedOut = vi.fn();
  const client = mockClient({
    reduceRoleGrant: vi.fn(async () => {
      throw new ConnectError('expired', Code.Unauthenticated);
    }),
  });
  render(page({ client, onUnauthenticated: signedOut }));
  fireEvent.change(screen.getByLabelText('Agent revision'), {
    target: { value: JSON.stringify(['agent:remy', agentRevision.toString()]) },
  });
  fireEvent.click(screen.getByRole('button', { name: 'Load current grant' }));
  await screen.findByRole('region', { name: 'Current role grant' });
  fireEvent.click(screen.getByRole('button', { name: 'Remove ship' }));
  fireEvent.click(screen.getByRole('button', { name: 'Review reduction' }));
  fireEvent.click(within(await screen.findByRole('dialog')).getByRole('button', { name: 'Confirm reduce' }));
  await waitFor(() => expect(signedOut).toHaveBeenCalledOnce());
  expect(screen.queryByRole('dialog')).toBeNull();
  expect(screen.queryByRole('region', { name: 'Current role grant' })).toBeNull();
});

it('clears an already-expired grant response and offers safe refresh', async () => {
  const client = mockClient({
    getRoleGrant: vi
      .fn()
      .mockResolvedValueOnce(grant({ expiresAtMs: BigInt(Date.now() - 1) }))
      .mockResolvedValueOnce(grant({ revision: grantRevision + 1n, expiresAtMs: BigInt(Date.now() + 60_000) })),
  });
  render(page({ client }));
  fireEvent.change(screen.getByLabelText('Agent revision'), {
    target: { value: JSON.stringify(['agent:remy', agentRevision.toString()]) },
  });
  fireEvent.click(screen.getByRole('button', { name: 'Load current grant' }));
  expect(await screen.findByText('Observed grant expired. Refresh to check for renewal.')).toBeVisible();
  expect(screen.queryByRole('region', { name: 'Current role grant' })).toBeNull();
  expect(screen.queryByRole('button', { name: 'Review reduction' })).toBeNull();
  expect(screen.queryByRole('button', { name: 'Revoke grant' })).toBeNull();
  fireEvent.click(screen.getByRole('button', { name: 'Refresh grant' }));
  expect(await screen.findByRole('region', { name: 'Current role grant' })).toBeVisible();
  expect(screen.getByRole('button', { name: 'Review reduction' })).toBeVisible();
  expect(screen.queryByText('Observed grant expired. Refresh to check for renewal.')).toBeNull();
});

it('clears grant fields and a pending review dialog when the wall clock passes expiry', async () => {
  vi.useFakeTimers({ shouldAdvanceTime: true });
  const expires = BigInt(Date.now() + 5_000);
  const client = mockClient({
    getRoleGrant: vi.fn(async () => grant({ expiresAtMs: expires })),
  });
  await loadRemy(client);
  fireEvent.click(screen.getByRole('button', { name: 'Remove ship' }));
  fireEvent.click(screen.getByRole('button', { name: 'Review reduction' }));
  expect(await screen.findByRole('dialog')).toBeVisible();

  await act(async () => {
    await vi.advanceTimersByTimeAsync(1_000);
  });
  expect(screen.getByRole('dialog')).toBeVisible();
  expect(screen.getByText('Current grant')).toBeVisible();

  await act(async () => {
    await vi.advanceTimersByTimeAsync(4_500);
  });
  expect(screen.getByText('Observed grant expired. Refresh to check for renewal.')).toBeVisible();
  expect(screen.queryByRole('dialog')).toBeNull();
  expect(screen.queryByRole('region', { name: 'Current role grant' })).toBeNull();
  expect(screen.queryByRole('button', { name: 'Remove author' })).toBeNull();
  expect(client.reduceRoleGrant).not.toHaveBeenCalled();
});

it('blocks confirm mutations after observed expiry and keeps refresh available', async () => {
  vi.useFakeTimers({ shouldAdvanceTime: true });
  const expires = BigInt(Date.now() + 2_000);
  const client = mockClient({
    getRoleGrant: vi.fn(async () => grant({ expiresAtMs: expires })),
  });
  await loadRemy(client);
  fireEvent.click(screen.getByRole('button', { name: 'Remove ship' }));
  fireEvent.click(screen.getByRole('button', { name: 'Review reduction' }));
  expect(await screen.findByRole('dialog')).toBeVisible();

  await act(async () => {
    await vi.advanceTimersByTimeAsync(2_500);
  });
  expect(screen.queryByRole('dialog')).toBeNull();
  expect(screen.getByText('Observed grant expired. Refresh to check for renewal.')).toBeVisible();
  expect(screen.getByRole('button', { name: 'Refresh grant' })).toBeVisible();
  expect(screen.queryByRole('button', { name: 'Confirm reduce' })).toBeNull();
  expect(screen.queryByRole('button', { name: 'Review reduction' })).toBeNull();
  expect(client.reduceRoleGrant).not.toHaveBeenCalled();
  expect(client.revokeRoleGrant).not.toHaveBeenCalled();
});

it('guards long expiry timers without treating a far deadline as due', async () => {
  vi.useFakeTimers({ shouldAdvanceTime: true });
  const duration = 30 * 24 * 60 * 60 * 1000;
  const client = mockClient({
    getRoleGrant: vi.fn(async () => grant({ expiresAtMs: BigInt(Date.now() + duration) })),
  });
  await loadRemy(client);
  expect(screen.getByRole('region', { name: 'Current role grant' })).toBeVisible();

  await act(async () => {
    await vi.advanceTimersByTimeAsync(maxTimer);
  });
  expect(screen.getByRole('region', { name: 'Current role grant' })).toBeVisible();
  expect(screen.queryByText('Observed grant expired. Refresh to check for renewal.')).toBeNull();
  expect(screen.getByRole('button', { name: 'Review reduction' })).toBeDisabled();
});

it('notifies the parent when reduce or revoke starts and when a grant is denied', async () => {
  const invalidated = vi.fn();
  const client = mockClient({
    getRoleGrant: vi
      .fn()
      .mockResolvedValueOnce(grant())
      .mockResolvedValueOnce(grant({ revision: grantRevision + 1n })),
    reduceRoleGrant: vi.fn(async () => {
      throw new ConnectError('conflict', Code.FailedPrecondition);
    }),
  });
  await loadRemy(client, invalidated);
  expect(invalidated).not.toHaveBeenCalled();

  fireEvent.click(screen.getByRole('button', { name: 'Remove ship' }));
  fireEvent.click(screen.getByRole('button', { name: 'Review reduction' }));
  expect(invalidated).toHaveBeenCalledTimes(1);
  fireEvent.click(within(await screen.findByRole('dialog')).getByRole('button', { name: 'Cancel' }));

  fireEvent.click(screen.getByRole('button', { name: 'Revoke grant' }));
  expect(invalidated).toHaveBeenCalledTimes(2);
  fireEvent.click(within(await screen.findByRole('dialog')).getByRole('button', { name: 'Cancel' }));

  fireEvent.click(screen.getByRole('button', { name: 'Remove author' }));
  fireEvent.click(screen.getByRole('button', { name: 'Review reduction' }));
  expect(invalidated).toHaveBeenCalledTimes(3);
  fireEvent.click(within(await screen.findByRole('dialog')).getByRole('button', { name: 'Confirm reduce' }));
  await waitFor(() => expect(invalidated).toHaveBeenCalledTimes(4));
  expect(await screen.findByText('Revision 9007199254740994')).toBeVisible();
});

it('notifies the parent when permission is denied for a loaded grant', async () => {
  const invalidated = vi.fn();
  const client = mockClient({
    getRoleGrant: vi.fn(async () => {
      throw new ConnectError('denied', Code.PermissionDenied);
    }),
  });
  render(page({ client, onGrantInvalidated: invalidated }));
  expect(invalidated).not.toHaveBeenCalled();
  fireEvent.change(screen.getByLabelText('Agent revision'), {
    target: { value: JSON.stringify(['agent:remy', agentRevision.toString()]) },
  });
  fireEvent.click(screen.getByRole('button', { name: 'Load current grant' }));
  await waitFor(() => expect(invalidated).toHaveBeenCalledOnce());
  expect(await screen.findByRole('alert')).toHaveTextContent('do not have access');
});

it('shows observed reserved units, remaining capacity, and observation time without inventing zeros', async () => {
  const client = mockClient({
    getRoleGrant: vi.fn(async () =>
      grant({
        claimCapacity: 8n,
        reservations: { reservedClaimBudget: 3n, observedAtMs },
      }),
    ),
  });
  await loadRemy(client);
  const observation = screen.getByLabelText('Active claim reservations');
  expect(observation).toHaveTextContent('3 of 8 units reserved');
  expect(observation).toHaveTextContent('5 remaining');
  expect(observation).toHaveTextContent('as of 2024-01-01T00:00:00.000Z');
  expect(observation).not.toHaveTextContent('provider');
  expect(observation).not.toHaveTextContent('authority');
  expect(observation).not.toHaveTextContent('billing');
});

it('keeps an exact zero reserved observation and reports remaining capacity', async () => {
  const client = mockClient({
    getRoleGrant: vi.fn(async () =>
      grant({
        claimCapacity: 9007199254740993n,
        reservations: { reservedClaimBudget: 0n, observedAtMs: 9007199254740993n },
      }),
    ),
  });
  await loadRemy(client);
  const observation = screen.getByLabelText('Active claim reservations');
  expect(observation).toHaveTextContent('0 of 9007199254740993 units reserved');
  expect(observation).toHaveTextContent('9007199254740993 remaining');
  expect(observation).toHaveTextContent('as of 9007199254740993 ms UTC');
  expect(observation).not.toHaveTextContent('unavailable');
});

it('reports over-capacity when observed reserved exceeds the grant capacity, including zero capacity', async () => {
  const client = mockClient({
    getRoleGrant: vi.fn(async () =>
      grant({
        claimCapacity: 0n,
        reservations: { reservedClaimBudget: 5n, observedAtMs },
      }),
    ),
  });
  await loadRemy(client);
  expect(screen.getByLabelText('Active claim reservations')).toHaveTextContent(
    '5 of 0 units reserved · over capacity by 5',
  );
});

it('warns in the reduce dialog when the proposed capacity falls below observed reserved', async () => {
  const client = mockClient({
    getRoleGrant: vi.fn(async () =>
      grant({
        claimCapacity: 8n,
        reservations: { reservedClaimBudget: 5n, observedAtMs },
      }),
    ),
  });
  await loadRemy(client);
  fireEvent.change(screen.getByLabelText('Claim capacity'), { target: { value: '3' } });
  fireEvent.click(screen.getByRole('button', { name: 'Review reduction' }));
  const warning = within(await screen.findByRole('dialog')).getByLabelText('Reduction over capacity');
  expect(warning).toHaveTextContent('5 units are already reserved');
  expect(warning).toHaveTextContent('This exceeds the proposed capacity of 3 by 2');
  expect(warning).toHaveTextContent('as of 2024-01-01T00:00:00.000Z');
  expect(warning).toHaveTextContent('New claims may be blocked');
  expect(warning).not.toHaveTextContent('authority');
  expect(warning).not.toHaveTextContent('provider');
});

it('is honest when reservation observation is unavailable and still allows reduce', async () => {
  const client = mockClient({
    getRoleGrant: vi
      .fn()
      .mockResolvedValueOnce(grant())
      .mockResolvedValueOnce(grant({ revision: grantRevision + 1n, claimCapacity: 3n, roles: ['author'] })),
  });
  await loadRemy(client);
  expect(screen.getByLabelText('Active claim reservations')).toHaveTextContent(
    'Claim reservations are unavailable right now',
  );
  expect(screen.getByLabelText('Active claim reservations')).not.toHaveTextContent('0 of');
  fireEvent.click(screen.getByRole('button', { name: 'Remove reviewer' }));
  fireEvent.change(screen.getByLabelText('Claim capacity'), { target: { value: '3' } });
  fireEvent.click(screen.getByRole('button', { name: 'Review reduction' }));
  fireEvent.click(within(await screen.findByRole('dialog')).getByRole('button', { name: 'Confirm reduce' }));
  await waitFor(() => expect(client.reduceRoleGrant).toHaveBeenCalledTimes(1));
  expect(await screen.findByText('Revision 9007199254740994')).toBeVisible();
});

it('clears reservation observation when the selected Agent revision changes', async () => {
  const client = mockClient({
    getRoleGrant: vi
      .fn()
      .mockResolvedValueOnce(
        grant({
          reservations: { reservedClaimBudget: 4n, observedAtMs },
        }),
      )
      .mockResolvedValueOnce(
        grant({
          agentId: 'agent:sage',
          agentRevision: 2n,
          claimCapacity: 1n,
        }),
      ),
  });
  await loadRemy(client);
  expect(screen.getByLabelText('Active claim reservations')).toHaveTextContent('4 of 8 units reserved');
  fireEvent.change(screen.getByLabelText('Agent revision'), {
    target: { value: JSON.stringify(['agent:sage', '2']) },
  });
  expect(screen.queryByLabelText('Active claim reservations')).toBeNull();
  fireEvent.click(screen.getByRole('button', { name: 'Load current grant' }));
  expect(await screen.findByLabelText('Active claim reservations')).toHaveTextContent(
    'Claim reservations are unavailable right now',
  );
  expect(screen.getByLabelText('Active claim reservations')).not.toHaveTextContent('4 of 8');
});

it('clears reservation observation when access is denied after load', async () => {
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
  await loadRemy(client);
  expect(screen.getByLabelText('Active claim reservations')).toHaveTextContent('2 of 8 units reserved');
  fireEvent.click(screen.getByRole('button', { name: 'Refresh grant' }));
  expect(await screen.findByRole('alert')).toHaveTextContent('do not have access');
  expect(screen.queryByLabelText('Active claim reservations')).toBeNull();
  expect(screen.queryByRole('region', { name: 'Current role grant' })).toBeNull();
});

it('shows shared Team limits with policy revision, observed time, and expiry', async () => {
  const client = mockClient({
    getRoleGrant: vi.fn(async () =>
      grant({
        reservations: { reservedClaimBudget: 3n, observedAtMs },
        workUsage: workUsage(),
      }),
    ),
  });
  await loadRemy(client);
  const limits = screen.getByLabelText('Shared Team limits');
  expect(limits).toHaveTextContent('policy revision 7');
  expect(limits).toHaveTextContent('expires 2100-01-01T00:53:20.000Z');
  expect(limits).toHaveTextContent('as of 2024-01-01T00:00:00.000Z');
  expect(limits).toHaveTextContent('Reserved units 3 of 6 · 3 remaining');
  expect(limits).toHaveTextContent('Concurrent claims 1 of 2 · 1 remaining');
  expect(limits).toHaveTextContent('Cumulative 7 of 10 (4 completed + 3 reserved) · 3 remaining');
  expect(limits).toHaveTextContent('Private delegations from this Agent 1 of 2 · 1 remaining');
  expect(limits).not.toHaveTextContent('Direct messages from this Agent');
  expect(limits).not.toHaveTextContent('Active handoffs for this Agent');
  expect(limits).toHaveTextContent('Provider charges are excluded');
});

it('keeps exact zero Team usage and distinguishes a zero limit from under-ceiling headroom', async () => {
  const client = mockClient({
    getRoleGrant: vi.fn(async () =>
      grant({
        reservations: { reservedClaimBudget: 0n, observedAtMs },
        workUsage: workUsage({
          reservedUnits: 0n,
          unitLimit: 9007199254740993n,
          activeClaims: 0n,
          claimLimit: 0n,
          completedUnits: 0n,
          cumulativeLimit: 9007199254740993n,
          outstandingDelegations: 0n,
          delegationLimit: 0n,
          policyRevision: 9007199254740993n,
        }),
      }),
    ),
  });
  await loadRemy(client);
  const limits = screen.getByLabelText('Shared Team limits');
  expect(limits).toHaveTextContent('Reserved units 0 of 9007199254740993 · 9007199254740993 remaining');
  expect(limits).toHaveTextContent('Concurrent claims 0 of 0 · limit is zero');
  expect(limits).toHaveTextContent(
    'Cumulative 0 of 9007199254740993 (0 completed + 0 reserved) · 9007199254740993 remaining',
  );
  expect(limits).toHaveTextContent('Private delegations from this Agent 0 of 0 · limit is zero');
  expect(limits).not.toHaveTextContent('Direct messages from this Agent');
  expect(limits).not.toHaveTextContent('Active handoffs for this Agent');
  expect(limits).toHaveTextContent('policy revision 9007199254740993');
  expect(limits).not.toHaveTextContent('unavailable');
});

it('marks Team limits at and over ceiling, including over a zero limit', async () => {
  const client = mockClient({
    getRoleGrant: vi.fn(async () =>
      grant({
        reservations: { reservedClaimBudget: 5n, observedAtMs },
        workUsage: workUsage({
          reservedUnits: 6n,
          unitLimit: 6n,
          activeClaims: 3n,
          claimLimit: 2n,
          completedUnits: 5n,
          cumulativeLimit: 10n,
          outstandingDelegations: 2n,
          delegationLimit: 0n,
        }),
      }),
    ),
  });
  await loadRemy(client);
  const limits = screen.getByLabelText('Shared Team limits');
  expect(limits).toHaveTextContent('Reserved units 6 of 6 · at ceiling');
  expect(limits).toHaveTextContent('Concurrent claims 3 of 2 · over ceiling by 1');
  expect(limits).toHaveTextContent('Cumulative 11 of 10 (5 completed + 6 reserved) · over ceiling by 1');
  expect(limits).toHaveTextContent('Private delegations from this Agent 2 of 0 · limit is zero · over ceiling by 2');
});

it.each([
  { outstanding: 0n, limit: 9007199254740993n, balance: '9007199254740993 remaining' },
  { outstanding: 2n, limit: 2n, balance: 'at ceiling' },
  { outstanding: 3n, limit: 0n, balance: 'limit is zero · over ceiling by 3' },
])('shows $outstanding unsettled direct messages with a limit of $limit', async ({ outstanding, limit, balance }) => {
  const client = mockClient({
    getRoleGrant: vi.fn(async () =>
      grant({
        reservations: { reservedClaimBudget: 3n, observedAtMs },
        workUsage: workUsage({ directMessages: { outstanding, limit } }),
      }),
    ),
  });
  await loadRemy(client);
  const limits = screen.getByLabelText('Shared Team limits');
  expect(limits).toHaveTextContent(`Direct messages from this Agent ${outstanding} of ${limit} · ${balance}`);
  expect(limits).toHaveTextContent('Direct messages count until settlement. Managed replies are excluded.');
  expect(limits).not.toHaveTextContent('Active handoffs for this Agent');
});

it.each([
  { active: 0n, limit: 9007199254740993n, balance: '9007199254740993 remaining' },
  { active: 2n, limit: 2n, balance: 'at ceiling' },
  { active: 3n, limit: 0n, balance: 'limit is zero · over ceiling by 3' },
])('shows $active active handoffs with a limit of $limit', async ({ active, limit, balance }) => {
  const client = mockClient({
    getRoleGrant: vi.fn(async () =>
      grant({
        reservations: { reservedClaimBudget: 3n, observedAtMs },
        workUsage: workUsage({
          directMessages: { outstanding: 1n, limit: 4n },
          activeHandoffs: { active, limit },
        }),
      }),
    ),
  });
  await loadRemy(client);
  const limits = screen.getByLabelText('Shared Team limits');
  expect(limits).toHaveTextContent(`Active handoffs for this Agent ${active} of ${limit} · ${balance}`);
  expect(limits).toHaveTextContent('Direct messages from this Agent 1 of 4');
  expect(limits).toHaveTextContent(
    'Active handoffs are counted from the first automatic turn reservation until acknowledgment or retirement.',
  );
  expect(limits).toHaveTextContent('Provider charges are excluded');
});

it('is honest when shared Team limits are unavailable and does not invent zeros', async () => {
  const client = mockClient({
    getRoleGrant: vi.fn(async () =>
      grant({
        reservations: { reservedClaimBudget: 2n, observedAtMs },
      }),
    ),
  });
  await loadRemy(client);
  const limits = screen.getByLabelText('Shared Team limits');
  expect(limits).toHaveTextContent('Shared Team limits are unavailable right now');
  expect(limits).not.toHaveTextContent('0 of');
  expect(limits).not.toHaveTextContent('Reserved units');
  expect(limits).not.toHaveTextContent('policy revision');
});

it('clears shared Team limits when the observed grant expires', async () => {
  const client = mockClient({
    getRoleGrant: vi
      .fn()
      .mockResolvedValueOnce(
        grant({
          expiresAtMs: BigInt(Date.now() - 1),
          reservations: { reservedClaimBudget: 2n, observedAtMs },
          workUsage: workUsage(),
        }),
      )
      .mockResolvedValueOnce(
        grant({
          revision: grantRevision + 1n,
          expiresAtMs: BigInt(Date.now() + 60_000),
          reservations: { reservedClaimBudget: 1n, observedAtMs },
          workUsage: workUsage({ reservedUnits: 1n, completedUnits: 0n }),
        }),
      ),
  });
  render(page({ client }));
  fireEvent.change(screen.getByLabelText('Agent revision'), {
    target: { value: JSON.stringify(['agent:remy', agentRevision.toString()]) },
  });
  fireEvent.click(screen.getByRole('button', { name: 'Load current grant' }));
  expect(await screen.findByText('Observed grant expired. Refresh to check for renewal.')).toBeVisible();
  expect(screen.queryByLabelText('Shared Team limits')).toBeNull();
  expect(screen.queryByText('Reserved units 3 of 6')).toBeNull();
  fireEvent.click(screen.getByRole('button', { name: 'Refresh grant' }));
  expect(await screen.findByLabelText('Shared Team limits')).toHaveTextContent('Reserved units 1 of 6');
  expect(screen.getByLabelText('Shared Team limits')).not.toHaveTextContent('Reserved units 3 of 6');
});

it('clears shared Team limits when the selected Agent revision changes', async () => {
  const client = mockClient({
    getRoleGrant: vi
      .fn()
      .mockResolvedValueOnce(
        grant({
          reservations: { reservedClaimBudget: 3n, observedAtMs },
          workUsage: workUsage(),
        }),
      )
      .mockResolvedValueOnce(
        grant({
          agentId: 'agent:sage',
          agentRevision: 2n,
          claimCapacity: 1n,
        }),
      ),
  });
  await loadRemy(client);
  expect(screen.getByLabelText('Shared Team limits')).toHaveTextContent('Reserved units 3 of 6');
  fireEvent.change(screen.getByLabelText('Agent revision'), {
    target: { value: JSON.stringify(['agent:sage', '2']) },
  });
  expect(screen.queryByLabelText('Shared Team limits')).toBeNull();
  fireEvent.click(screen.getByRole('button', { name: 'Load current grant' }));
  expect(await screen.findByLabelText('Shared Team limits')).toHaveTextContent(
    'Shared Team limits are unavailable right now',
  );
  expect(screen.getByLabelText('Shared Team limits')).not.toHaveTextContent('Reserved units 3 of 6');
});

it('clears shared Team limits when access is denied after load', async () => {
  const client = mockClient({
    getRoleGrant: vi
      .fn()
      .mockResolvedValueOnce(
        grant({
          reservations: { reservedClaimBudget: 2n, observedAtMs },
          workUsage: workUsage(),
        }),
      )
      .mockRejectedValueOnce(new ConnectError('denied', Code.PermissionDenied)),
  });
  await loadRemy(client);
  expect(screen.getByLabelText('Shared Team limits')).toHaveTextContent('Reserved units 3 of 6');
  fireEvent.click(screen.getByRole('button', { name: 'Refresh grant' }));
  expect(await screen.findByRole('alert')).toHaveTextContent('do not have access');
  expect(screen.queryByLabelText('Shared Team limits')).toBeNull();
  expect(screen.queryByRole('region', { name: 'Current role grant' })).toBeNull();
});

it('replaces shared Team limits on refresh after a grant change', async () => {
  const client = mockClient({
    getRoleGrant: vi
      .fn()
      .mockResolvedValueOnce(
        grant({
          reservations: { reservedClaimBudget: 3n, observedAtMs },
          workUsage: workUsage(),
        }),
      )
      .mockResolvedValueOnce(
        grant({
          revision: grantRevision + 1n,
          reservations: { reservedClaimBudget: 5n, observedAtMs },
          workUsage: workUsage({
            policyRevision: 8n,
            reservedUnits: 5n,
            activeClaims: 2n,
            completedUnits: 5n,
            outstandingDelegations: 0n,
          }),
        }),
      ),
  });
  await loadRemy(client);
  expect(screen.getByLabelText('Shared Team limits')).toHaveTextContent('policy revision 7');
  expect(screen.getByLabelText('Shared Team limits')).toHaveTextContent('Reserved units 3 of 6');
  fireEvent.click(screen.getByRole('button', { name: 'Refresh grant' }));
  await waitFor(() => expect(screen.getByLabelText('Shared Team limits')).toHaveTextContent('policy revision 8'));
  const limits = screen.getByLabelText('Shared Team limits');
  expect(limits).toHaveTextContent('Reserved units 5 of 6 · 1 remaining');
  expect(limits).toHaveTextContent('Concurrent claims 2 of 2 · at ceiling');
  expect(limits).toHaveTextContent('Cumulative 10 of 10 (5 completed + 5 reserved) · at ceiling');
  expect(limits).toHaveTextContent('Private delegations from this Agent 0 of 2 · 2 remaining');
  expect(limits).not.toHaveTextContent('Reserved units 3 of 6');
});
