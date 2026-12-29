import { Code, ConnectError } from '@connectrpc/connect';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';

import type { MembershipClient } from './membership-client';
import { MembershipPanel } from './membership-panel';
import type { Roster } from './roster-client';

const projectId = 'shop.eu';
const teamId = 'checkout.*';
const revision = 1001n;

function roster(overrides: Partial<Roster> = {}): Roster {
  return {
    tenant: 'tenant.demo',
    project: projectId,
    teamId,
    revision,
    members: ['agent:quinn', 'agent:remy'],
    ...overrides,
  };
}

function mockClient(partial: Partial<MembershipClient> = {}): MembershipClient {
  return {
    createTeam: vi.fn(async () => roster({ revision: 1n, members: [] })),
    addMember: vi.fn(async (input) =>
      roster({
        revision: input.expectedRevision + 1n,
        members: [...input.expectedMembers, input.agentId].sort(),
      }),
    ),
    removeMember: vi.fn(async (input) =>
      roster({
        revision: input.expectedRevision + 1n,
        members: input.expectedMembers.filter((member: string) => member !== input.agentId),
      }),
    ),
    ...partial,
  };
}

function page({
  client = mockClient(),
  current,
  missingRoster = false,
  onChanged = vi.fn(),
  onUnauthenticated = vi.fn(),
  queries = new QueryClient(),
}: {
  client?: MembershipClient;
  current?: Roster;
  missingRoster?: boolean;
  onChanged?: () => void;
  onUnauthenticated?: () => void;
  queries?: QueryClient;
} = {}) {
  return (
    <QueryClientProvider client={queries}>
      <MembershipPanel
        tag="current"
        project={projectId}
        teamId={teamId}
        roster={missingRoster ? undefined : (current ?? roster())}
        onChanged={onChanged}
        onUnauthenticated={onUnauthenticated}
        client={client}
      />
    </QueryClientProvider>
  );
}

afterEach(() => {
  vi.restoreAllMocks();
  expect(window.localStorage.length).toBe(0);
  expect(window.sessionStorage.length).toBe(0);
});

it('creates a missing team only after explicit review and confirmation', async () => {
  const onChanged = vi.fn();
  const client = mockClient();
  render(page({ client, missingRoster: true, onChanged }));
  expect(screen.getByText(/No team found/)).toBeVisible();
  expect(client.createTeam).not.toHaveBeenCalled();
  fireEvent.click(screen.getByRole('button', { name: 'Review create team' }));
  const dialog = within(await screen.findByRole('dialog'));
  expect(dialog.getByText(/Create an empty team at revision 1/)).toBeVisible();
  fireEvent.click(dialog.getByRole('button', { name: 'Confirm create' }));
  await waitFor(() => expect(client.createTeam).toHaveBeenCalledWith({ project: projectId, teamId }));
  expect(onChanged).toHaveBeenCalledOnce();
  expect(screen.queryByRole('dialog')).toBeNull();
});

it('adds a typed Agent ID with the exact observed revision and no optimistic members', async () => {
  const onChanged = vi.fn();
  const client = mockClient();
  const queries = new QueryClient();
  const view = render(page({ client, onChanged, queries }));
  fireEvent.change(screen.getByLabelText('Agent ID to add'), { target: { value: 'agent:sage' } });
  fireEvent.click(screen.getByRole('button', { name: 'Review add' }));
  const dialog = within(await screen.findByRole('dialog'));
  expect(dialog.getByText(/Revision 1001/)).toBeVisible();
  expect(dialog.getByText('agent:sage')).toBeVisible();
  expect(client.addMember).not.toHaveBeenCalled();
  fireEvent.click(dialog.getByRole('button', { name: 'Confirm add' }));
  await waitFor(() =>
    expect(client.addMember).toHaveBeenCalledWith(
      expect.objectContaining({
        project: projectId,
        teamId,
        tenant: 'tenant.demo',
        agentId: 'agent:sage',
        expectedRevision: revision,
        expectedMembers: ['agent:quinn', 'agent:remy'],
      }),
    ),
  );
  expect(onChanged).toHaveBeenCalledOnce();
  expect(screen.queryByText('agent:sage')).toBeNull();
  view.rerender(
    page({
      client,
      current: roster({ revision: revision + 1n, members: ['agent:quinn', 'agent:remy', 'agent:sage'] }),
      onChanged,
      queries,
    }),
  );
  expect(await screen.findByText('agent:sage')).toBeVisible();
  expect(screen.getByText('Revision 1002')).toBeVisible();
});

it('removes a selected current member only after confirmation at the original revision', async () => {
  const client = mockClient();
  const original = 9007199254740993n;
  render(page({ client, current: roster({ revision: original }) }));
  const members = within(screen.getByRole('list', { name: 'Team members' }));
  fireEvent.click(members.getAllByRole('button', { name: 'Review remove' })[1]!);
  const dialog = within(await screen.findByRole('dialog'));
  expect(dialog.getByText('agent:remy')).toBeVisible();
  expect(dialog.getByText(/Revision 9007199254740993/)).toBeVisible();
  fireEvent.click(dialog.getByRole('button', { name: 'Confirm remove' }));
  await waitFor(() =>
    expect(client.removeMember).toHaveBeenCalledWith(
      expect.objectContaining({
        agentId: 'agent:remy',
        expectedRevision: original,
        expectedMembers: ['agent:quinn', 'agent:remy'],
      }),
    ),
  );
});

it('rejects a stale draft when the roster revision changes and never rebases the edit', async () => {
  const client = mockClient({
    addMember: vi.fn(async () => {
      throw new ConnectError('conflict', Code.Aborted);
    }),
  });
  const onChanged = vi.fn();
  const queries = new QueryClient();
  const view = render(page({ client, onChanged, queries }));
  fireEvent.change(screen.getByLabelText('Agent ID to add'), { target: { value: 'agent:sage' } });
  fireEvent.click(screen.getByRole('button', { name: 'Review add' }));
  await screen.findByRole('dialog');
  view.rerender(page({ client, current: roster({ revision: revision + 7n }), onChanged, queries }));
  await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
  expect(screen.getByRole('alert')).toHaveTextContent('Team membership changed');
  expect(screen.getByText(/previous draft was discarded/)).toBeVisible();
  expect(client.addMember).not.toHaveBeenCalled();

  fireEvent.change(screen.getByLabelText('Agent ID to add'), { target: { value: 'agent:sage' } });
  fireEvent.click(screen.getByRole('button', { name: 'Review add' }));
  fireEvent.click(within(await screen.findByRole('dialog')).getByRole('button', { name: 'Confirm add' }));
  await waitFor(() => expect(client.addMember).toHaveBeenCalledTimes(1));
  expect(client.addMember).toHaveBeenCalledWith(expect.objectContaining({ expectedRevision: revision + 7n }));
  await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
  expect(onChanged).toHaveBeenCalled();
  expect(screen.queryByRole('button', { name: /Retry/ })).toBeNull();
});

it('treats uncertain results as incomplete and refreshes without retrying', async () => {
  const onChanged = vi.fn();
  const client = mockClient({
    removeMember: vi.fn(async () => {
      throw new ConnectError('timeout', Code.DeadlineExceeded);
    }),
  });
  render(page({ client, onChanged }));
  fireEvent.click(screen.getAllByRole('button', { name: 'Review remove' })[0]!);
  fireEvent.click(within(await screen.findByRole('dialog')).getByRole('button', { name: 'Confirm remove' }));
  await waitFor(() => expect(onChanged).toHaveBeenCalledOnce());
  expect(screen.queryByRole('dialog')).toBeNull();
  expect(screen.getByRole('alert')).toHaveTextContent('uncertain');
  expect(client.removeMember).toHaveBeenCalledTimes(1);
});

it('fails closed when permission is denied after a mutation', async () => {
  const denied = mockClient({
    addMember: vi.fn(async () => {
      throw new ConnectError('denied', Code.PermissionDenied);
    }),
  });
  render(page({ client: denied }));
  fireEvent.change(screen.getByLabelText('Agent ID to add'), { target: { value: 'agent:sage' } });
  fireEvent.click(screen.getByRole('button', { name: 'Review add' }));
  fireEvent.click(within(await screen.findByRole('dialog')).getByRole('button', { name: 'Confirm add' }));
  expect(await screen.findByRole('alert')).toHaveTextContent('do not have access');
  expect(screen.queryByLabelText('Agent ID to add')).toBeNull();
  expect(screen.queryByRole('button', { name: 'Review add' })).toBeNull();
});

it('signs out when a membership mutation is unauthenticated', async () => {
  const signedOut = vi.fn();
  const client = mockClient({
    createTeam: vi.fn(async () => {
      throw new ConnectError('Sign in again.', Code.Unauthenticated);
    }),
  });
  render(page({ client, missingRoster: true, onUnauthenticated: signedOut }));
  fireEvent.click(screen.getByRole('button', { name: 'Review create team' }));
  fireEvent.click(within(await screen.findByRole('dialog')).getByRole('button', { name: 'Confirm create' }));
  await waitFor(() => expect(signedOut).toHaveBeenCalledOnce());
  expect(screen.queryByText('Team membership')).toBeNull();
});

it('disables add for blank or duplicate Agent IDs before opening review', () => {
  render(page());
  expect(screen.getByRole('button', { name: 'Review add' })).toBeDisabled();
  fireEvent.change(screen.getByLabelText('Agent ID to add'), { target: { value: 'agent:remy' } });
  expect(screen.getByRole('button', { name: 'Review add' })).toBeDisabled();
  fireEvent.change(screen.getByLabelText('Agent ID to add'), { target: { value: ' agent:sage' } });
  expect(screen.getByRole('button', { name: 'Review add' })).toBeDisabled();
});

it('shows the remaining number of additions only for the last 32 changes', () => {
  const queries = new QueryClient();
  const view = render(page({ current: roster({ revision: 16352n }), queries }));
  expect(screen.queryByText(/You can add at most/)).toBeNull();
  expect(screen.queryByText(/can only remove members/)).toBeNull();

  view.rerender(page({ current: roster({ revision: 16353n }), queries }));
  expect(screen.getByText(/You can add at most 32 more members/)).toBeVisible();
  fireEvent.change(screen.getByLabelText('Agent ID to add'), { target: { value: 'agent:sage' } });
  expect(screen.getByRole('button', { name: 'Review add' })).toBeEnabled();

  view.rerender(page({ current: roster({ revision: 16384n }), queries }));
  expect(screen.getByText(/You can add at most 1 more member/)).toBeVisible();
  expect(screen.queryByText(/can only remove members/)).toBeNull();
  expect(screen.getByRole('button', { name: 'Review add' })).toBeEnabled();
});

it('blocks further additions at revision 16385 while keeping remove available', async () => {
  const client = mockClient();
  render(page({ client, current: roster({ revision: 16385n }) }));
  expect(screen.getByText(/can only remove members/)).toBeVisible();
  expect(screen.queryByText(/You can add at most/)).toBeNull();
  expect(screen.getByLabelText('Agent ID to add')).toBeDisabled();
  fireEvent.change(screen.getByLabelText('Agent ID to add'), { target: { value: 'agent:sage' } });
  expect(screen.getByRole('button', { name: 'Review add' })).toBeDisabled();
  expect(client.addMember).not.toHaveBeenCalled();

  const members = within(screen.getByRole('list', { name: 'Team members' }));
  fireEvent.click(members.getAllByRole('button', { name: 'Review remove' })[0]!);
  const dialog = within(await screen.findByRole('dialog'));
  expect(dialog.getByText(/Revision 16385/)).toBeVisible();
  fireEvent.click(dialog.getByRole('button', { name: 'Confirm remove' }));
  await waitFor(() =>
    expect(client.removeMember).toHaveBeenCalledWith(
      expect.objectContaining({
        agentId: 'agent:quinn',
        expectedRevision: 16385n,
      }),
    ),
  );
});

it('keeps remove available in the revocation-only tail above 16385', async () => {
  const client = mockClient();
  render(page({ client, current: roster({ revision: 16386n, members: ['agent:remy'] }) }));
  expect(screen.getByText(/can only remove members/)).toBeVisible();
  expect(screen.getByRole('button', { name: 'Review add' })).toBeDisabled();

  fireEvent.click(screen.getByRole('button', { name: 'Review remove' }));
  fireEvent.click(within(await screen.findByRole('dialog')).getByRole('button', { name: 'Confirm remove' }));
  await waitFor(() =>
    expect(client.removeMember).toHaveBeenCalledWith(
      expect.objectContaining({ agentId: 'agent:remy', expectedRevision: 16386n }),
    ),
  );
});

it('discards an unconfirmed addition when another edit consumes the last slot', async () => {
  const client = mockClient();
  const queries = new QueryClient();
  const view = render(page({ client, current: roster({ revision: 16384n }), queries }));
  fireEvent.change(screen.getByLabelText('Agent ID to add'), { target: { value: 'agent:sage' } });
  fireEvent.click(screen.getByRole('button', { name: 'Review add' }));
  await screen.findByRole('dialog');
  view.rerender(page({ client, current: roster({ revision: 16385n }), queries }));
  await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
  expect(screen.getByRole('alert')).toHaveTextContent('Team membership changed');
  expect(screen.getByLabelText('Agent ID to add')).toHaveValue('');
  expect(screen.getByRole('button', { name: 'Review add' })).toBeDisabled();
  expect(client.addMember).not.toHaveBeenCalled();
});

it('refreshes after a capacity refusal without repeating a removal', async () => {
  const onChanged = vi.fn();
  const client = mockClient({
    removeMember: vi.fn(async () => {
      throw new ConnectError('limit', Code.ResourceExhausted);
    }),
  });
  render(page({ client, onChanged }));
  fireEvent.click(screen.getAllByRole('button', { name: 'Review remove' })[0]!);
  fireEvent.click(within(await screen.findByRole('dialog')).getByRole('button', { name: 'Confirm remove' }));
  await waitFor(() => expect(onChanged).toHaveBeenCalledOnce());
  expect(screen.getByRole('alert')).toHaveTextContent('no capacity for this change');
  expect(client.removeMember).toHaveBeenCalledTimes(1);
});
