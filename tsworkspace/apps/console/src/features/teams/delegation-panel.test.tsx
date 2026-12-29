import { Code, ConnectError } from '@connectrpc/connect';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';

import type { AgentPresence } from './activity-client';
import type { DelegationBound, DelegationClient, DelegationRead } from './delegation-client';
import { DelegationPanel } from './delegation-panel';
import type { RoleGrantClient, RoleGrantRead } from './role-grant-client';

const projectId = 'shop.eu';
const teamId = 'checkout.*';

const agentRevision = 9007199254740993n;
const policyRevision = 9007199254740993n;
const ceilingExpiresAtMs = 4_102_448_000_000n;
const grantExpiresAtMs = 4_102_444_800_000n;
const observedAtMs = 1_704_067_200_000n;
const maxTimer = 2_147_483_647;

function presence(overrides: Partial<AgentPresence> = {}): AgentPresence {
  return {
    agentId: 'agent:remy',
    agentRevision,
    availability: 'ready',
    condition: '',
    deliveryCapability: 'on_user_prompt',
    expiresAtMs: grantExpiresAtMs,
    ...overrides,
  };
}

function bound(overrides: Partial<DelegationBound> = {}): DelegationBound {
  return {
    roles: ['author', 'reviewer'],
    capabilities: ['verify', 'ship'],
    claimCapacity: 8n,
    expiresAtMs: ceilingExpiresAtMs,
    ...overrides,
  };
}

function read(overrides: Partial<DelegationRead> = {}): DelegationRead {
  const ceiling = 'ceiling' in overrides ? overrides.ceiling : bound();
  const grant =
    'grant' in overrides
      ? overrides.grant
      : bound({
          roles: ['author', 'reviewer'],
          capabilities: ['verify', 'ship'],
          claimCapacity: 8n,
          expiresAtMs: grantExpiresAtMs,
        });
  return {
    policyRevision,
    closed: false,
    canModifyGrant: true,
    observedAtMs,
    ...overrides,
    ceiling,
    grant,
  };
}

function mockClient(partial: Partial<DelegationClient> = {}): DelegationClient {
  return {
    getDelegation: vi.fn(async () => read()),
    grantDelegation: vi.fn(async (input) => ({
      policyRevision: input.expectedRevision + 1n,
      grant: {
        roles: [...input.roles].sort(),
        capabilities: [...input.capabilities].sort(),
        claimCapacity: input.claimCapacity,
        expiresAtMs: input.expiresAtMs,
      },
    })),
    reduceDelegation: vi.fn(async (input) => ({
      policyRevision: input.expectedRevision + 1n,
      grant: {
        roles: [...input.roles].sort(),
        capabilities: [...input.capabilities].sort(),
        claimCapacity: input.claimCapacity,
        expiresAtMs: input.expiresAtMs,
      },
    })),
    revokeDelegation: vi.fn(async (input) => ({ policyRevision: input.expectedRevision + 1n })),
    ...partial,
  };
}

function assignment(overrides: Partial<RoleGrantRead> = {}): RoleGrantRead {
  return {
    agentId: 'agent:remy',
    agentRevision,
    revision: policyRevision,
    roles: ['author', 'reviewer', 'publisher'],
    capabilities: ['verify', 'ship', 'draft'],
    claimCapacity: 5n,
    expiresAtMs: grantExpiresAtMs - 1_000n,
    ...overrides,
  };
}

function mockRoleGrants(partial: Partial<RoleGrantClient> = {}): RoleGrantClient {
  return {
    getRoleGrant: vi.fn(async () => assignment()),
    reduceRoleGrant: vi.fn(async () => assignment()),
    revokeRoleGrant: vi.fn(async (input) => ({ revision: input.expectedRevision })),
    ...partial,
  };
}

function page({
  client = mockClient(),
  roleGrants = mockRoleGrants(),
  project = projectId,
  team = teamId,
  agents = [presence(), presence({ agentId: 'agent:sage', agentRevision: 2n })],
  onUnauthenticated = vi.fn(),
  onDelegationInvalidated,
}: {
  client?: DelegationClient;
  roleGrants?: RoleGrantClient;
  project?: string;
  team?: string;
  agents?: readonly AgentPresence[];
  onUnauthenticated?: () => void;
  onDelegationInvalidated?: () => void;
} = {}) {
  return (
    <QueryClientProvider client={new QueryClient()}>
      <DelegationPanel
        project={project}
        teamId={team}
        tag="current"
        agents={agents}
        onUnauthenticated={onUnauthenticated}
        onDelegationInvalidated={onDelegationInvalidated}
        client={client}
        roleGrants={roleGrants}
      />
    </QueryClientProvider>
  );
}

async function loadRemy(
  client: DelegationClient = mockClient(),
  onDelegationInvalidated?: () => void,
  roleGrants: RoleGrantClient = mockRoleGrants(),
) {
  render(page({ client, roleGrants, onDelegationInvalidated }));
  fireEvent.change(screen.getByLabelText('Delegation target'), {
    target: { value: JSON.stringify(['agent:remy', agentRevision.toString()]) },
  });
  fireEvent.click(screen.getByRole('button', { name: 'Load delegation' }));
  await screen.findByRole('region', { name: 'Current operator delegation' });
  return client;
}

afterEach(() => {
  vi.useRealTimers();
  vi.restoreAllMocks();
  expect(window.localStorage.length).toBe(0);
  expect(window.sessionStorage.length).toBe(0);
});

it('lists only current Agent revisions and loads a delegation on demand', async () => {
  const client = mockClient();
  const roleGrants = mockRoleGrants();
  render(page({ client, roleGrants }));
  expect(client.getDelegation).not.toHaveBeenCalled();
  expect(screen.getByRole('option', { name: /agent:remy · Agent revision 9007199254740993/ })).toBeInTheDocument();
  expect(screen.getByRole('option', { name: /agent:sage · Agent revision 2/ })).toBeInTheDocument();
  fireEvent.change(screen.getByLabelText('Delegation target'), {
    target: { value: JSON.stringify(['agent:remy', agentRevision.toString()]) },
  });
  expect(client.getDelegation).not.toHaveBeenCalled();
  fireEvent.click(screen.getByRole('button', { name: 'Load delegation' }));
  const current = within(await screen.findByRole('region', { name: 'Current operator delegation' }));
  expect(current.getByText('Current delegation')).toBeVisible();
  expect(current.getByText('agent:remy')).toBeVisible();
  expect(current.getByLabelText('Ceiling')).toBeVisible();
  expect(current.getByLabelText('Operator grant')).toBeVisible();
  const overlap = within(await screen.findByLabelText('Observed Work limits'));
  expect(overlap.getByText(/Shared roles author, reviewer/)).toBeVisible();
  expect(overlap.getByText(/Claim capacity limit 5/)).toBeVisible();
  expect(overlap.getByText(/host checks both grants again/)).toBeVisible();
  expect(roleGrants.getRoleGrant).toHaveBeenCalledWith(
    expect.objectContaining({
      projectId,
      teamId,
      agentId: 'agent:remy',
      agentRevision,
    }),
  );
  expect(client.getDelegation).toHaveBeenCalledWith(
    expect.objectContaining({
      projectId,
      teamId,
      agentId: 'agent:remy',
      agentRevision,
    }),
  );
});

it('does not invent effective authority when the matching role assignment is missing', async () => {
  const roleGrants = mockRoleGrants({
    getRoleGrant: vi.fn(async () => {
      throw new ConnectError('missing', Code.NotFound);
    }),
  });
  await loadRemy(mockClient(), undefined, roleGrants);
  expect(await screen.findByText(/No matching role assignment/)).toBeVisible();
  expect(screen.queryByLabelText('Observed Work limits')).toBeNull();
});

it('requires confirmation before granting within the ceiling and binds the policy revision', async () => {
  const client = mockClient({
    getDelegation: vi
      .fn()
      .mockResolvedValueOnce(read({ grant: undefined }))
      .mockResolvedValueOnce(
        read({
          policyRevision: policyRevision + 1n,
          grant: bound({
            roles: ['author'],
            capabilities: ['verify'],
            claimCapacity: 3n,
            expiresAtMs: grantExpiresAtMs,
          }),
        }),
      ),
  });
  await loadRemy(client);
  fireEvent.click(screen.getByRole('button', { name: 'Add author' }));
  fireEvent.click(screen.getByRole('button', { name: 'Add verify' }));
  fireEvent.change(screen.getByLabelText('Claim capacity'), { target: { value: '3' } });
  fireEvent.change(screen.getByLabelText('Expires at (ms UTC)'), { target: { value: grantExpiresAtMs.toString() } });
  fireEvent.click(screen.getByRole('button', { name: 'Review grant' }));
  const dialog = within(await screen.findByRole('dialog'));
  expect(dialog.getByText(/Policy revision 9007199254740993/)).toBeVisible();
  expect(client.grantDelegation).not.toHaveBeenCalled();
  fireEvent.click(dialog.getByRole('button', { name: 'Confirm grant' }));
  await waitFor(() => expect(client.grantDelegation).toHaveBeenCalledTimes(1));
  expect(client.grantDelegation).toHaveBeenCalledWith(
    expect.objectContaining({
      projectId,
      teamId,
      agentId: 'agent:remy',
      agentRevision,
      expectedRevision: policyRevision,
      roles: ['author'],
      capabilities: ['verify'],
      claimCapacity: 3n,
      expiresAtMs: grantExpiresAtMs,
    }),
  );
  expect(await screen.findByText('Policy revision 9007199254740994')).toBeVisible();
});

it('requires confirmation before reducing and binds the exact policy revision', async () => {
  const client = mockClient({
    getDelegation: vi
      .fn()
      .mockResolvedValueOnce(read())
      .mockResolvedValueOnce(
        read({
          policyRevision: policyRevision + 1n,
          grant: bound({
            roles: ['author'],
            capabilities: ['verify', 'ship'],
            claimCapacity: 3n,
            expiresAtMs: grantExpiresAtMs,
          }),
        }),
      ),
  });
  await loadRemy(client);
  fireEvent.click(screen.getByRole('button', { name: 'Remove reviewer' }));
  fireEvent.change(screen.getByLabelText('Claim capacity'), { target: { value: '3' } });
  fireEvent.click(screen.getByRole('button', { name: 'Review reduction' }));
  const dialog = within(await screen.findByRole('dialog'));
  expect(dialog.getByText(/Policy revision 9007199254740993/)).toBeVisible();
  expect(client.reduceDelegation).not.toHaveBeenCalled();
  fireEvent.click(dialog.getByRole('button', { name: 'Confirm reduce' }));
  await waitFor(() => expect(client.reduceDelegation).toHaveBeenCalledTimes(1));
  expect(client.reduceDelegation).toHaveBeenCalledWith(
    expect.objectContaining({
      expectedRevision: policyRevision,
      roles: ['author'],
      capabilities: ['verify', 'ship'],
      claimCapacity: 3n,
      expiresAtMs: grantExpiresAtMs,
    }),
  );
  expect(await screen.findByText('Policy revision 9007199254740994')).toBeVisible();
});

it('requires clear confirmation before revoke', async () => {
  const client = mockClient();
  await loadRemy(client);
  fireEvent.click(screen.getByRole('button', { name: 'Revoke grant' }));
  const dialog = within(await screen.findByRole('dialog'));
  expect(dialog.getByText(/This removes the operator grant/)).toBeVisible();
  expect(client.revokeDelegation).not.toHaveBeenCalled();
  fireEvent.click(dialog.getByRole('button', { name: 'Confirm revoke' }));
  await waitFor(() => expect(client.revokeDelegation).toHaveBeenCalledTimes(1));
  expect(client.revokeDelegation).toHaveBeenCalledWith(
    expect.objectContaining({
      agentId: 'agent:remy',
      agentRevision,
      expectedRevision: policyRevision,
    }),
  );
  expect(await screen.findByText(/Revoked delegation at policy revision 9007199254740994/)).toBeVisible();
});

it('refreshes and regrants after revoke without changing the Agent selection', async () => {
  const client = mockClient({
    getDelegation: vi
      .fn()
      .mockResolvedValueOnce(read())
      .mockResolvedValueOnce(read({ grant: undefined, policyRevision: policyRevision + 1n }))
      .mockResolvedValueOnce(
        read({
          policyRevision: policyRevision + 2n,
          grant: bound({
            roles: ['author'],
            capabilities: ['verify'],
            claimCapacity: 3n,
            expiresAtMs: grantExpiresAtMs,
          }),
        }),
      ),
  });
  await loadRemy(client);
  expect(screen.getByLabelText('Delegation target')).toHaveValue(
    JSON.stringify(['agent:remy', agentRevision.toString()]),
  );
  fireEvent.click(screen.getByRole('button', { name: 'Revoke grant' }));
  fireEvent.click(within(await screen.findByRole('dialog')).getByRole('button', { name: 'Confirm revoke' }));
  expect(await screen.findByText(/Revoked delegation at policy revision 9007199254740994/)).toBeVisible();
  expect(screen.getByLabelText('Delegation target')).toHaveValue(
    JSON.stringify(['agent:remy', agentRevision.toString()]),
  );
  fireEvent.click(screen.getByRole('button', { name: 'Refresh delegation' }));
  expect(await screen.findByRole('region', { name: 'Current operator delegation' })).toBeVisible();
  expect(screen.getByLabelText('Delegation target')).toHaveValue(
    JSON.stringify(['agent:remy', agentRevision.toString()]),
  );
  fireEvent.click(screen.getByRole('button', { name: 'Add author' }));
  fireEvent.click(screen.getByRole('button', { name: 'Add verify' }));
  fireEvent.change(screen.getByLabelText('Claim capacity'), { target: { value: '3' } });
  fireEvent.change(screen.getByLabelText('Expires at (ms UTC)'), { target: { value: grantExpiresAtMs.toString() } });
  fireEvent.click(screen.getByRole('button', { name: 'Review grant' }));
  fireEvent.click(within(await screen.findByRole('dialog')).getByRole('button', { name: 'Confirm grant' }));
  await waitFor(() => expect(client.grantDelegation).toHaveBeenCalledTimes(1));
  expect(client.grantDelegation).toHaveBeenCalledWith(
    expect.objectContaining({
      agentId: 'agent:remy',
      agentRevision,
      expectedRevision: policyRevision + 1n,
      roles: ['author'],
      capabilities: ['verify'],
      claimCapacity: 3n,
      expiresAtMs: grantExpiresAtMs,
    }),
  );
  expect(screen.getByLabelText('Delegation target')).toHaveValue(
    JSON.stringify(['agent:remy', agentRevision.toString()]),
  );
  expect(await screen.findByText('Policy revision 9007199254740995')).toBeVisible();
});

it('reloads on conflict and clears the confirm dialog', async () => {
  const client = mockClient({
    getDelegation: vi
      .fn()
      .mockResolvedValueOnce(read())
      .mockResolvedValueOnce(
        read({
          policyRevision: 9007199254740997n,
          grant: bound({ roles: ['author'], claimCapacity: 2n, expiresAtMs: grantExpiresAtMs }),
        }),
      ),
    reduceDelegation: vi.fn(async () => {
      throw new ConnectError('conflict', Code.Aborted);
    }),
  });
  await loadRemy(client);
  fireEvent.click(screen.getByRole('button', { name: 'Remove ship' }));
  fireEvent.click(screen.getByRole('button', { name: 'Review reduction' }));
  fireEvent.click(within(await screen.findByRole('dialog')).getByRole('button', { name: 'Confirm reduce' }));
  await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
  expect(await screen.findByText('Policy revision 9007199254740997')).toBeVisible();
  expect(client.getDelegation).toHaveBeenCalledTimes(2);
  expect(screen.getByRole('alert')).toHaveTextContent('delegation policy changed');
});

it('fails closed on access loss and signs out when unauthenticated', async () => {
  const signedOut = vi.fn();
  const client = mockClient({
    getDelegation: vi.fn(async () => {
      throw new ConnectError('gone', Code.Unauthenticated);
    }),
  });
  render(page({ client, onUnauthenticated: signedOut }));
  fireEvent.change(screen.getByLabelText('Delegation target'), {
    target: { value: JSON.stringify(['agent:remy', agentRevision.toString()]) },
  });
  fireEvent.click(screen.getByRole('button', { name: 'Load delegation' }));
  await waitFor(() => expect(signedOut).toHaveBeenCalledOnce());
  expect(screen.queryByRole('region', { name: 'Current operator delegation' })).toBeNull();
});

it('fails closed when permission is denied after load', async () => {
  const client = mockClient({
    getDelegation: vi.fn(async () => {
      throw new ConnectError('denied', Code.PermissionDenied);
    }),
  });
  render(page({ client }));
  fireEvent.change(screen.getByLabelText('Delegation target'), {
    target: { value: JSON.stringify(['agent:remy', agentRevision.toString()]) },
  });
  fireEvent.click(screen.getByRole('button', { name: 'Load delegation' }));
  expect(await screen.findByRole('alert')).toHaveTextContent('do not have access');
  expect(screen.queryByRole('button', { name: 'Review reduction' })).toBeNull();
  expect(screen.queryByRole('button', { name: 'Review grant' })).toBeNull();
});

it('clears a stale loaded delegation when the Agent leaves the listed revisions', async () => {
  const client = mockClient();
  const view = render(page({ client }));
  fireEvent.change(screen.getByLabelText('Delegation target'), {
    target: { value: JSON.stringify(['agent:remy', agentRevision.toString()]) },
  });
  fireEvent.click(screen.getByRole('button', { name: 'Load delegation' }));
  await screen.findByRole('region', { name: 'Current operator delegation' });
  view.rerender(page({ client, agents: [presence({ agentId: 'agent:sage', agentRevision: 2n })] }));
  expect(screen.queryByRole('region', { name: 'Current operator delegation' })).toBeNull();
  expect(screen.getByLabelText('Delegation target')).toHaveValue('');
  expect(screen.getByRole('button', { name: 'Load delegation' })).toBeDisabled();
});

it('hides mutation controls when can_modify_grant is false', async () => {
  const client = mockClient({
    getDelegation: vi.fn(async () => read({ canModifyGrant: false })),
  });
  await loadRemy(client);
  expect(screen.getByText(/cannot grant, reduce, or revoke/)).toBeVisible();
  expect(screen.queryByRole('button', { name: 'Review reduction' })).toBeNull();
  expect(screen.queryByRole('button', { name: 'Revoke grant' })).toBeNull();
  expect(screen.queryByRole('button', { name: 'Review grant' })).toBeNull();
});

it('handles a closed ceiling without offering mutations', async () => {
  const client = mockClient({
    getDelegation: vi.fn(async () =>
      read({
        closed: true,
        ceiling: undefined,
        grant: undefined,
        canModifyGrant: false,
      }),
    ),
  });
  render(page({ client }));
  fireEvent.change(screen.getByLabelText('Delegation target'), {
    target: { value: JSON.stringify(['agent:remy', agentRevision.toString()]) },
  });
  fireEvent.click(screen.getByRole('button', { name: 'Load delegation' }));
  expect(await screen.findByText(/ceiling for this Agent revision is closed/)).toBeVisible();
  expect(screen.queryByRole('button', { name: 'Review grant' })).toBeNull();
});

it('handles a missing ceiling without inventing limits', async () => {
  const client = mockClient({
    getDelegation: vi.fn(async () =>
      read({
        policyRevision: 0n,
        ceiling: undefined,
        grant: undefined,
      }),
    ),
  });
  render(page({ client }));
  fireEvent.change(screen.getByLabelText('Delegation target'), {
    target: { value: JSON.stringify(['agent:remy', agentRevision.toString()]) },
  });
  fireEvent.click(screen.getByRole('button', { name: 'Load delegation' }));
  expect(await screen.findByText(/No independent ceiling is published/)).toBeVisible();
  expect(screen.queryByLabelText('Operator grant')).toBeNull();
});

it('clears an already-expired ceiling response and offers safe refresh', async () => {
  const client = mockClient({
    getDelegation: vi
      .fn()
      .mockResolvedValueOnce(read({ ceiling: bound({ expiresAtMs: BigInt(Date.now() - 1) }), grant: undefined }))
      .mockResolvedValueOnce(read({ policyRevision: policyRevision + 1n })),
  });
  render(page({ client }));
  fireEvent.change(screen.getByLabelText('Delegation target'), {
    target: { value: JSON.stringify(['agent:remy', agentRevision.toString()]) },
  });
  fireEvent.click(screen.getByRole('button', { name: 'Load delegation' }));
  expect(await screen.findByText('The ceiling has expired for this Agent revision.')).toBeVisible();
  expect(screen.queryByRole('region', { name: 'Current operator delegation' })).toBeNull();
  fireEvent.click(screen.getByRole('button', { name: 'Refresh delegation' }));
  expect(await screen.findByRole('region', { name: 'Current operator delegation' })).toBeVisible();
});

it('disables reduce on an expired stored grant and requires revoke before regrant', async () => {
  vi.useFakeTimers({ shouldAdvanceTime: true });
  const expires = BigInt(Date.now() + 5_000);
  const client = mockClient({
    getDelegation: vi.fn(async () =>
      read({
        ceiling: bound({ expiresAtMs: BigInt(Date.now() + 60_000) }),
        grant: bound({
          roles: ['author', 'reviewer'],
          capabilities: ['verify', 'ship'],
          claimCapacity: 8n,
          expiresAtMs: expires,
        }),
      }),
    ),
  });
  await loadRemy(client);
  fireEvent.click(screen.getByRole('button', { name: 'Remove ship' }));
  fireEvent.click(screen.getByRole('button', { name: 'Review reduction' }));
  expect(await screen.findByRole('dialog')).toBeVisible();

  await act(async () => {
    await vi.advanceTimersByTimeAsync(5_500);
  });
  expect(screen.queryByRole('dialog')).toBeNull();
  expect(screen.getByText(/Revoke it before granting again/)).toBeVisible();
  expect(screen.getByLabelText('Expired operator grant')).toBeVisible();
  expect(screen.queryByLabelText('Operator grant')).toBeNull();
  expect(screen.queryByRole('button', { name: 'Review reduction' })).toBeNull();
  expect(screen.queryByRole('button', { name: 'Review grant' })).toBeNull();
  expect(screen.getByRole('button', { name: 'Revoke grant' })).toBeVisible();
  expect(client.reduceDelegation).not.toHaveBeenCalled();
  expect(client.grantDelegation).not.toHaveBeenCalled();
});

it('treats a grant as expired from observed_at_ms even when the wall clock is earlier', async () => {
  const client = mockClient({
    getDelegation: vi.fn(async () =>
      read({
        observedAtMs: grantExpiresAtMs,
        ceiling: bound({ expiresAtMs: ceilingExpiresAtMs }),
        grant: bound({
          roles: ['author'],
          capabilities: ['verify'],
          claimCapacity: 3n,
          expiresAtMs: grantExpiresAtMs,
        }),
      }),
    ),
  });
  await loadRemy(client);
  expect(screen.getByText(/Revoke it before granting again/)).toBeVisible();
  expect(screen.queryByRole('button', { name: 'Review reduction' })).toBeNull();
  expect(screen.queryByRole('button', { name: 'Review grant' })).toBeNull();
  expect(screen.getByRole('button', { name: 'Revoke grant' })).toBeVisible();
  fireEvent.click(screen.getByRole('button', { name: 'Revoke grant' }));
  fireEvent.click(within(await screen.findByRole('dialog')).getByRole('button', { name: 'Confirm revoke' }));
  await waitFor(() => expect(client.revokeDelegation).toHaveBeenCalledTimes(1));
  expect(client.revokeDelegation).toHaveBeenCalledWith(
    expect.objectContaining({
      expectedRevision: policyRevision,
      agentId: 'agent:remy',
      agentRevision,
    }),
  );
});

it('hides revoke for an expired grant when can_modify_grant is false', async () => {
  const client = mockClient({
    getDelegation: vi.fn(async () =>
      read({
        canModifyGrant: false,
        observedAtMs: grantExpiresAtMs,
        grant: bound({
          roles: ['author'],
          capabilities: ['verify'],
          claimCapacity: 3n,
          expiresAtMs: grantExpiresAtMs,
        }),
      }),
    ),
  });
  await loadRemy(client);
  expect(screen.getByText(/Revoke it before granting again/)).toBeVisible();
  expect(screen.getByText(/cannot grant, reduce, or revoke/)).toBeVisible();
  expect(screen.queryByRole('button', { name: 'Revoke grant' })).toBeNull();
});

it('does not offer reduce when capacity would increase past the grant', async () => {
  const client = mockClient();
  await loadRemy(client);
  fireEvent.change(screen.getByLabelText('Claim capacity'), { target: { value: '9' } });
  expect(screen.getByRole('button', { name: 'Review reduction' })).toBeDisabled();
  expect(client.reduceDelegation).not.toHaveBeenCalled();
});

it('guards long expiry timers without treating a far deadline as due', async () => {
  vi.useFakeTimers({ shouldAdvanceTime: true });
  const duration = 30 * 24 * 60 * 60 * 1000;
  const client = mockClient({
    getDelegation: vi.fn(async () =>
      read({
        ceiling: bound({ expiresAtMs: BigInt(Date.now() + duration) }),
        grant: bound({
          roles: ['author', 'reviewer'],
          capabilities: ['verify', 'ship'],
          claimCapacity: 8n,
          expiresAtMs: BigInt(Date.now() + duration),
        }),
      }),
    ),
  });
  await loadRemy(client);
  expect(screen.getByRole('region', { name: 'Current operator delegation' })).toBeVisible();

  await act(async () => {
    await vi.advanceTimersByTimeAsync(maxTimer);
  });
  expect(screen.getByRole('region', { name: 'Current operator delegation' })).toBeVisible();
  expect(screen.queryByText(/The ceiling has expired/)).toBeNull();
  expect(screen.getByRole('button', { name: 'Review reduction' })).toBeDisabled();
});
