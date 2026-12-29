import { Code, ConnectError } from '@connectrpc/connect';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';

import type { AgentPresence } from './activity-client';
import type { DelegationBound, DelegationClient, DelegationRead } from './delegation-client';
import { DelegationPanel } from './delegation-panel';
import { AssignmentOverlapBesideDelegation, DelegationOverlapBesideAssignment } from './effective-grant-overlap';
import type { RoleGrantClient, RoleGrantRead, RoleGrantRef } from './role-grant-client';
import { RoleGrantPanel } from './role-grant-panel';

const projectId = 'shop.eu';
const teamId = 'checkout.*';
const agentRevision = 9007199254740993n;
const grantExpiresAtMs = 4_102_444_800_000n;
const assignmentExpiresAtMs = 4_102_444_700_000n;
const observedAtMs = 1_704_067_200_000n;

function scope(overrides: Partial<RoleGrantRef> = {}): RoleGrantRef {
  return {
    projectId,
    teamId,
    agentId: 'agent:remy',
    agentRevision,
    ...overrides,
  };
}

function assignment(overrides: Partial<RoleGrantRead> = {}): RoleGrantRead {
  return {
    agentId: 'agent:remy',
    agentRevision,
    revision: 11n,
    roles: ['author', 'publisher', 'reviewer'],
    capabilities: ['draft', 'ship', 'verify'],
    claimCapacity: 8n,
    expiresAtMs: assignmentExpiresAtMs,
    ...overrides,
  };
}

function bound(overrides: Partial<DelegationBound> = {}): DelegationBound {
  return {
    roles: ['author', 'reviewer'],
    capabilities: ['ship', 'verify'],
    claimCapacity: 3n,
    expiresAtMs: grantExpiresAtMs,
    ...overrides,
  };
}

function delegation(overrides: Partial<DelegationRead> = {}): DelegationRead {
  return {
    policyRevision: 9n,
    closed: false,
    canModifyGrant: true,
    observedAtMs,
    ceiling: bound({ claimCapacity: 8n, expiresAtMs: grantExpiresAtMs + 1_000n }),
    grant: bound(),
    ...overrides,
  };
}

function roleClient(partial: Partial<RoleGrantClient> = {}): RoleGrantClient {
  return {
    getRoleGrant: vi.fn(async () => assignment()),
    reduceRoleGrant: vi.fn(async () => assignment()),
    revokeRoleGrant: vi.fn(async (input) => ({ revision: input.expectedRevision })),
    ...partial,
  };
}

function delegationClient(partial: Partial<DelegationClient> = {}): DelegationClient {
  return {
    getDelegation: vi.fn(async () => delegation()),
    grantDelegation: vi.fn(async () => ({ policyRevision: 10n, grant: bound() })),
    reduceDelegation: vi.fn(async () => ({ policyRevision: 10n, grant: bound() })),
    revokeDelegation: vi.fn(async (input) => ({ policyRevision: input.expectedRevision + 1n })),
    ...partial,
  };
}

afterEach(() => {
  vi.restoreAllMocks();
  expect(window.localStorage.length).toBe(0);
  expect(window.sessionStorage.length).toBe(0);
});

it('hides expired assignments in both panels when the host clock is ahead of the browser', async () => {
  const client = delegationClient({
    getDelegation: vi.fn(async () => delegation({ observedAtMs: assignmentExpiresAtMs })),
  });
  render(
    <QueryClientProvider client={new QueryClient()}>
      <DelegationOverlapBesideAssignment
        tag="current"
        scope={scope()}
        assignment={assignment()}
        client={client}
        onUnauthenticated={vi.fn()}
      />
      <AssignmentOverlapBesideDelegation
        tag="current"
        scope={scope()}
        operatorGrant={bound()}
        observedAtMs={assignmentExpiresAtMs}
        client={roleClient()}
        onUnauthenticated={vi.fn()}
      />
    </QueryClientProvider>,
  );
  await waitFor(() => expect(screen.getAllByText(/role assignment has expired/i)).toHaveLength(2));
  expect(screen.queryByText(/Shared roles/)).toBeNull();
});

it('uses the later reservation observation when the operator grant expires between reads', async () => {
  const role = assignment({
    expiresAtMs: grantExpiresAtMs + 1_000n,
    reservations: { reservedClaimBudget: 0n, observedAtMs: grantExpiresAtMs },
  });
  render(
    <QueryClientProvider client={new QueryClient()}>
      <DelegationOverlapBesideAssignment
        tag="current"
        scope={scope()}
        assignment={role}
        client={delegationClient()}
        onUnauthenticated={vi.fn()}
      />
      <AssignmentOverlapBesideDelegation
        tag="current"
        scope={scope()}
        operatorGrant={bound()}
        observedAtMs={observedAtMs}
        client={roleClient({ getRoleGrant: async () => role })}
        onUnauthenticated={vi.fn()}
      />
    </QueryClientProvider>,
  );
  expect(await screen.findByText(/No live operator grant/)).toBeVisible();
  expect(await screen.findByText(/operator grant has expired/)).toBeVisible();
  expect(screen.queryByLabelText('Observed Work limits')).toBeNull();
});

it('shows the narrowest live overlap beside an operator grant without using reservations', async () => {
  const client = roleClient({
    getRoleGrant: vi.fn(async () =>
      assignment({
        claimCapacity: 8n,
        reservations: { reservedClaimBudget: 7n, observedAtMs },
      }),
    ),
  });
  render(
    <QueryClientProvider client={new QueryClient()}>
      <AssignmentOverlapBesideDelegation
        tag="current"
        scope={scope()}
        operatorGrant={bound({ claimCapacity: 3n })}
        observedAtMs={observedAtMs}
        client={client}
        onUnauthenticated={vi.fn()}
      />
    </QueryClientProvider>,
  );
  const overlap = within(await screen.findByLabelText('Observed Work limits'));
  expect(overlap.getByText(/Shared roles author, reviewer/)).toBeVisible();
  expect(overlap.getByText(/Shared capabilities ship, verify/)).toBeVisible();
  expect(overlap.getByText(/Claim capacity limit 3/)).toBeVisible();
  expect(overlap.getByText(/Earliest expiry/)).toBeVisible();
  expect(overlap.getByText(/host checks both grants again/)).toBeVisible();
  expect(overlap.queryByText(/reserv/i)).toBeNull();
  expect(client.getRoleGrant).toHaveBeenCalledWith(
    expect.objectContaining({ agentId: 'agent:remy', agentRevision, signal: expect.any(AbortSignal) }),
  );
});

it('hides effective authority when the matching assignment is unavailable', async () => {
  const client = roleClient({
    getRoleGrant: vi.fn(async () => {
      throw new ConnectError('missing', Code.NotFound);
    }),
  });
  render(
    <QueryClientProvider client={new QueryClient()}>
      <AssignmentOverlapBesideDelegation
        tag="current"
        scope={scope()}
        operatorGrant={bound()}
        observedAtMs={observedAtMs}
        client={client}
        onUnauthenticated={vi.fn()}
      />
    </QueryClientProvider>,
  );
  expect(await screen.findByText(/No matching role assignment/)).toBeVisible();
  expect(screen.queryByLabelText('Observed Work limits')).toBeNull();
});

it('shows the narrowest live overlap beside a role assignment when the operator grant is live', async () => {
  const client = delegationClient();
  render(
    <QueryClientProvider client={new QueryClient()}>
      <DelegationOverlapBesideAssignment
        tag="current"
        scope={scope()}
        assignment={assignment({ claimCapacity: 5n, roles: ['author', 'reviewer'], capabilities: ['verify'] })}
        client={client}
        onUnauthenticated={vi.fn()}
      />
    </QueryClientProvider>,
  );
  const overlap = within(await screen.findByLabelText('Observed Work limits'));
  expect(overlap.getByText(/Shared roles author, reviewer/)).toBeVisible();
  expect(overlap.getByText(/Shared capabilities verify/)).toBeVisible();
  expect(overlap.getByText(/Claim capacity limit 3/)).toBeVisible();
});

it('does not invent operator authority when independent approval has no live grant', async () => {
  const client = delegationClient({
    getDelegation: vi.fn(async () => delegation({ grant: undefined })),
  });
  render(
    <QueryClientProvider client={new QueryClient()}>
      <DelegationOverlapBesideAssignment
        tag="current"
        scope={scope()}
        assignment={assignment()}
        client={client}
        onUnauthenticated={vi.fn()}
      />
    </QueryClientProvider>,
  );
  expect(await screen.findByText(/No live operator grant/)).toBeVisible();
  expect(screen.queryByLabelText('Observed Work limits')).toBeNull();
});

it('fails closed on assignment denial without leaving overlap terms', async () => {
  const client = roleClient({
    getRoleGrant: vi.fn(async () => {
      throw new ConnectError('denied', Code.PermissionDenied);
    }),
  });
  render(
    <QueryClientProvider client={new QueryClient()}>
      <AssignmentOverlapBesideDelegation
        tag="current"
        scope={scope()}
        operatorGrant={bound()}
        observedAtMs={observedAtMs}
        client={client}
        onUnauthenticated={vi.fn()}
      />
    </QueryClientProvider>,
  );
  expect(await screen.findByRole('alert')).toHaveTextContent('do not have access');
  expect(screen.queryByLabelText('Observed Work limits')).toBeNull();
});

it('reports empty shared roles without inventing Work authority', async () => {
  const client = roleClient({
    getRoleGrant: vi.fn(async () => assignment({ roles: ['publisher'], capabilities: ['draft'] })),
  });
  render(
    <QueryClientProvider client={new QueryClient()}>
      <AssignmentOverlapBesideDelegation
        tag="current"
        scope={scope()}
        operatorGrant={bound({ roles: ['author'], capabilities: ['verify'] })}
        observedAtMs={observedAtMs}
        client={client}
        onUnauthenticated={vi.fn()}
      />
    </QueryClientProvider>,
  );
  const overlap = within(await screen.findByLabelText('Observed Work limits'));
  expect(overlap.getByText(/No shared roles/)).toBeVisible();
  expect(overlap.queryByText(/Claim capacity limit/)).toBeNull();
});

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

function panelCard(title: 'Role grants' | 'Operator delegation') {
  const heading = screen.getByRole('heading', { name: title });
  const card = heading.closest('[data-slot="card"]');
  if (!(card instanceof HTMLElement)) throw new Error(`missing ${title} card`);
  return within(card);
}

async function loadBothPanels(roleGrants: RoleGrantClient, delegations: DelegationClient) {
  const agents = [presence(), presence({ agentId: 'agent:sage', agentRevision: 2n })];
  render(
    <QueryClientProvider client={new QueryClient()}>
      <RoleGrantPanel
        project={projectId}
        teamId={teamId}
        tag="current"
        agents={agents}
        onUnauthenticated={vi.fn()}
        client={roleGrants}
        delegations={delegations}
      />
      <DelegationPanel
        project={projectId}
        teamId={teamId}
        tag="current"
        agents={agents}
        onUnauthenticated={vi.fn()}
        client={delegations}
        roleGrants={roleGrants}
      />
    </QueryClientProvider>,
  );
  const roles = panelCard('Role grants');
  const operators = panelCard('Operator delegation');
  fireEvent.change(roles.getByLabelText('Agent revision'), {
    target: { value: JSON.stringify(['agent:remy', agentRevision.toString()]) },
  });
  fireEvent.click(roles.getByRole('button', { name: 'Load current grant' }));
  fireEvent.change(operators.getByLabelText('Delegation target'), {
    target: { value: JSON.stringify(['agent:remy', agentRevision.toString()]) },
  });
  fireEvent.click(operators.getByRole('button', { name: 'Load delegation' }));
  await roles.findByRole('region', { name: 'Current role grant' });
  await operators.findByRole('region', { name: 'Current operator delegation' });
  await waitFor(() => expect(screen.getAllByLabelText('Observed Work limits')).toHaveLength(2));
}

it('refreshes the delegation panel overlap after a role grant reduction with both panels open', async () => {
  let currentAssignment = assignment({ claimCapacity: 8n, roles: ['author', 'reviewer'], capabilities: ['verify'] });
  const roleGrants = roleClient({
    getRoleGrant: vi.fn(async () => currentAssignment),
    reduceRoleGrant: vi.fn(async (input) => {
      currentAssignment = assignment({
        revision: input.expectedRevision + 1n,
        roles: [...input.roles],
        capabilities: [...input.capabilities],
        claimCapacity: input.claimCapacity,
        expiresAtMs: input.expiresAtMs,
      });
      return currentAssignment;
    }),
  });
  const delegations = delegationClient();
  await loadBothPanels(roleGrants, delegations);
  for (const overlap of screen.getAllByLabelText('Observed Work limits')) {
    expect(overlap).toHaveTextContent(/Claim capacity limit 3/);
  }

  const roles = panelCard('Role grants');
  fireEvent.click(roles.getByRole('button', { name: 'Remove reviewer' }));
  fireEvent.change(roles.getByLabelText('Claim capacity'), { target: { value: '2' } });
  fireEvent.click(roles.getByRole('button', { name: 'Review reduction' }));
  const dialog = within(await screen.findByRole('dialog'));
  expect(dialog.getByText(/Reduce role grant/)).toBeVisible();
  fireEvent.click(dialog.getByRole('button', { name: 'Confirm reduce' }));
  await waitFor(() => expect(roleGrants.reduceRoleGrant).toHaveBeenCalledTimes(1));

  await waitFor(() => {
    const overlaps = screen.getAllByLabelText('Observed Work limits');
    expect(overlaps).toHaveLength(2);
    for (const overlap of overlaps) {
      expect(overlap).toHaveTextContent(/Shared roles author/);
      expect(overlap).toHaveTextContent(/Claim capacity limit 2/);
      expect(overlap).not.toHaveTextContent(/reviewer/);
    }
  });
  expect(panelCard('Operator delegation').getByRole('region', { name: 'Current operator delegation' })).toBeVisible();
});

it('clears the role grant panel overlap after operator grant revocation with both panels open', async () => {
  let currentDelegation = delegation();
  const roleGrants = roleClient();
  const delegations = delegationClient({
    getDelegation: vi.fn(async () => currentDelegation),
    revokeDelegation: vi.fn(async (input) => {
      currentDelegation = delegation({ grant: undefined, policyRevision: input.expectedRevision + 1n });
      return { policyRevision: input.expectedRevision + 1n };
    }),
  });
  await loadBothPanels(roleGrants, delegations);
  expect(screen.getAllByLabelText('Observed Work limits')).toHaveLength(2);

  const operators = panelCard('Operator delegation');
  fireEvent.click(operators.getByRole('button', { name: 'Revoke grant' }));
  const dialog = within(await screen.findByRole('dialog'));
  expect(dialog.getByText(/Revoke operator grant/)).toBeVisible();
  fireEvent.click(dialog.getByRole('button', { name: 'Confirm revoke' }));
  await waitFor(() => expect(delegations.revokeDelegation).toHaveBeenCalledTimes(1));

  await waitFor(() => {
    expect(screen.queryByLabelText('Observed Work limits')).toBeNull();
    expect(screen.getByText(/Revoked delegation at policy revision/)).toBeVisible();
  });
  expect(await panelCard('Role grants').findByText(/No live operator grant/)).toBeVisible();
  expect(panelCard('Role grants').getByRole('region', { name: 'Current role grant' })).toBeVisible();
});

it('refreshes the matching role panel when the operator switches targets during revocation', async () => {
  let complete!: () => void;
  let current = delegation();
  const pending = new Promise<void>((resolve) => {
    complete = resolve;
  });
  const delegations = delegationClient({
    getDelegation: vi.fn(async () => current),
    revokeDelegation: vi.fn(async (input) => {
      await pending;
      current = delegation({ grant: undefined, policyRevision: input.expectedRevision + 1n });
      return { policyRevision: current.policyRevision };
    }),
  });
  await loadBothPanels(roleClient(), delegations);
  const operators = panelCard('Operator delegation');
  fireEvent.click(operators.getByRole('button', { name: 'Revoke grant' }));
  fireEvent.click(within(await screen.findByRole('dialog')).getByRole('button', { name: 'Confirm revoke' }));
  await waitFor(() => expect(delegations.revokeDelegation).toHaveBeenCalledOnce());
  fireEvent.change(operators.getByLabelText('Delegation target'), {
    target: { value: JSON.stringify(['agent:sage', '2']) },
  });
  expect(screen.queryByRole('dialog')).toBeNull();
  complete();
  expect(await panelCard('Role grants').findByText(/No live operator grant/)).toBeVisible();
  expect(screen.queryByLabelText('Observed Work limits')).toBeNull();
});

it('preserves unfinished role grant drafts for another Agent when remy delegation mutates', async () => {
  let remyDelegation = delegation();
  const roleGrants = roleClient({
    getRoleGrant: vi.fn(async (input) => {
      if (input.agentId === 'agent:sage') {
        return assignment({
          agentId: 'agent:sage',
          agentRevision: 2n,
          revision: 3n,
          roles: ['author', 'publisher'],
          capabilities: ['draft'],
          claimCapacity: 4n,
        });
      }
      return assignment();
    }),
  });
  const delegations = delegationClient({
    getDelegation: vi.fn(async (input) => {
      if (input.agentId === 'agent:sage') {
        return delegation({
          grant: bound({ roles: ['author'], capabilities: ['draft'], claimCapacity: 2n }),
          ceiling: bound({ roles: ['author', 'publisher'], capabilities: ['draft'], claimCapacity: 4n }),
        });
      }
      return remyDelegation;
    }),
    reduceDelegation: vi.fn(async (input) => {
      remyDelegation = delegation({
        policyRevision: input.expectedRevision + 1n,
        grant: bound({
          roles: [...input.roles],
          capabilities: [...input.capabilities],
          claimCapacity: input.claimCapacity,
          expiresAtMs: input.expiresAtMs,
        }),
      });
      return { policyRevision: remyDelegation.policyRevision, grant: remyDelegation.grant! };
    }),
  });
  const agents = [presence(), presence({ agentId: 'agent:sage', agentRevision: 2n })];
  render(
    <QueryClientProvider client={new QueryClient()}>
      <RoleGrantPanel
        project={projectId}
        teamId={teamId}
        tag="current"
        agents={agents}
        onUnauthenticated={vi.fn()}
        client={roleGrants}
        delegations={delegations}
      />
      <DelegationPanel
        project={projectId}
        teamId={teamId}
        tag="current"
        agents={agents}
        onUnauthenticated={vi.fn()}
        client={delegations}
        roleGrants={roleGrants}
      />
    </QueryClientProvider>,
  );

  const roles = panelCard('Role grants');
  const operators = panelCard('Operator delegation');
  fireEvent.change(roles.getByLabelText('Agent revision'), {
    target: { value: JSON.stringify(['agent:sage', '2']) },
  });
  fireEvent.click(roles.getByRole('button', { name: 'Load current grant' }));
  await roles.findByRole('region', { name: 'Current role grant' });
  fireEvent.click(roles.getByRole('button', { name: 'Remove publisher' }));
  fireEvent.change(roles.getByLabelText('Claim capacity'), { target: { value: '3' } });

  fireEvent.change(operators.getByLabelText('Delegation target'), {
    target: { value: JSON.stringify(['agent:remy', agentRevision.toString()]) },
  });
  fireEvent.click(operators.getByRole('button', { name: 'Load delegation' }));
  await operators.findByLabelText('Observed Work limits');
  fireEvent.click(operators.getByRole('button', { name: 'Remove ship' }));
  fireEvent.change(operators.getByLabelText('Claim capacity'), { target: { value: '2' } });
  fireEvent.click(operators.getByRole('button', { name: 'Review reduction' }));
  fireEvent.click(within(await screen.findByRole('dialog')).getByRole('button', { name: 'Confirm reduce' }));

  await waitFor(() => expect(delegations.reduceDelegation).toHaveBeenCalled());
  expect(roles.getByText('agent:sage')).toBeVisible();
  expect(roles.queryByRole('button', { name: 'Remove publisher' })).toBeNull();
  expect(roles.getByRole('button', { name: 'Remove author' })).toBeVisible();
  expect(roles.getByLabelText('Claim capacity')).toHaveValue('3');
});
