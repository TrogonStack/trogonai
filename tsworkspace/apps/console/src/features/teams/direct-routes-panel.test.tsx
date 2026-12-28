import { Code, ConnectError } from '@connectrpc/connect';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';

import type { DirectRoutes, DirectRoutesClient } from './direct-routes-client';
import { DirectRoutesPanel } from './direct-routes-panel';

const projectId = 'shop.eu';
const teamId = 'checkout.*';
const members = ['agent:quinn', 'agent:remy', 'agent:sage'] as const;

function routes(overrides: Partial<DirectRoutes> = {}): DirectRoutes {
  return {
    revision: 9007199254740993n,
    mode: 'mesh',
    supervisorAgentId: '',
    ...overrides,
  };
}

function mockClient(partial: Partial<DirectRoutesClient> = {}): DirectRoutesClient {
  return {
    getDirectRoutes: vi.fn(async () => routes()),
    setDirectRoutes: vi.fn(async (input) =>
      routes({
        revision: input.expectedRevision + 1n,
        mode: input.mode,
        supervisorAgentId: input.supervisorAgentId,
      }),
    ),
    ...partial,
  };
}

function page({
  client = mockClient(),
  project = projectId,
  team = teamId,
  memberIds = members,
  onUnauthenticated = vi.fn(),
}: {
  client?: DirectRoutesClient;
  project?: string;
  team?: string;
  memberIds?: readonly string[];
  onUnauthenticated?: () => void;
} = {}) {
  return (
    <QueryClientProvider client={new QueryClient()}>
      <DirectRoutesPanel
        project={project}
        teamId={team}
        memberIds={memberIds}
        onUnauthenticated={onUnauthenticated}
        client={client}
        tag="current"
      />
    </QueryClientProvider>
  );
}

afterEach(() => {
  vi.restoreAllMocks();
  expect(window.localStorage.length).toBe(0);
  expect(window.sessionStorage.length).toBe(0);
});

it('shows authorized mesh truth and the consequences of a supervisor change', async () => {
  const client = mockClient();
  render(page({ client }));
  const current = within(await screen.findByRole('region', { name: 'Current direct routes' }));
  expect(current.getByText('Current routing')).toBeVisible();
  expect(current.getByText('Mesh')).toBeVisible();
  expect(current.getByText(/Teammates in the same collaboration can exchange private messages/)).toBeVisible();
  const topology = within(current.getByRole('region', { name: 'Authorized routes' }));
  expect(topology.getByText(/Sessions must also share a collaboration/)).toBeVisible();
  expect(topology.getByLabelText('agent:quinn to agent:remy, authorized')).toBeVisible();
  expect(screen.queryByText('Observed paths')).toBeNull();
  expect(client.getDirectRoutes).toHaveBeenCalledWith(projectId, teamId, expect.any(AbortSignal));
  fireEvent.click(screen.getByRole('radio', { name: /Supervisor/ }));
  expect(screen.getByLabelText('Supervisor Agent')).toBeVisible();
  expect(screen.getByRole('option', { name: 'agent:quinn' })).toBeInTheDocument();
  expect(screen.getByRole('option', { name: 'agent:remy' })).toBeInTheDocument();
  expect(screen.getAllByText(/Worker-to-worker private communication is blocked/).length).toBeGreaterThan(0);
  expect(screen.getAllByText(/Shared channels and work stay unchanged/).length).toBeGreaterThan(0);
});

it('shows supervisor spokes from signed policy and clears them when the lead leaves', async () => {
  const client = mockClient({
    getDirectRoutes: vi.fn(async () => routes({ mode: 'supervisor', supervisorAgentId: 'agent:quinn' })),
  });
  const view = render(page({ client }));
  const current = within(await screen.findByRole('region', { name: 'Current direct routes' }));
  expect(current.getByLabelText('agent:remy to agent:quinn, authorized')).toBeVisible();
  expect(current.getByLabelText('agent:quinn to agent:sage, authorized')).toBeVisible();
  expect(current.queryByLabelText('agent:remy to agent:sage, authorized')).toBeNull();

  view.rerender(page({ client, memberIds: ['agent:remy', 'agent:sage'] }));
  expect(await screen.findByText(/outside current membership/)).toBeVisible();
  expect(screen.queryByLabelText(/agent:.* to agent:.*, authorized/)).toBeNull();
  expect(within(screen.getByRole('region', { name: 'Authorized routes' })).queryByRole('list')).toBeNull();
});

it('requires explicit confirmation and reuses the request id on retry', async () => {
  const client = mockClient({
    setDirectRoutes: vi
      .fn()
      .mockRejectedValueOnce(new ConnectError('temporary', Code.Unavailable))
      .mockResolvedValueOnce(
        routes({ revision: 9007199254740994n, mode: 'supervisor', supervisorAgentId: 'agent:remy' }),
      ),
  });
  render(page({ client }));
  await screen.findByText('Current routing');
  fireEvent.click(screen.getByRole('radio', { name: /Supervisor/ }));
  fireEvent.change(screen.getByLabelText('Supervisor Agent'), { target: { value: 'agent:remy' } });
  fireEvent.click(screen.getByRole('button', { name: 'Review change' }));
  const dialog = within(await screen.findByRole('dialog'));
  expect(dialog.getByText(/Revision 9007199254740993/)).toBeVisible();
  expect(dialog.getByText(/Change from/)).toHaveTextContent(/Supervisor/);
  expect(dialog.getByText(/Change from/)).toHaveTextContent(/agent:remy/);
  expect(client.setDirectRoutes).not.toHaveBeenCalled();
  fireEvent.click(dialog.getByRole('button', { name: 'Confirm apply' }));
  expect(await dialog.findByRole('alert')).toHaveTextContent('unavailable');
  fireEvent.click(dialog.getByRole('button', { name: 'Retry apply' }));
  await waitFor(() => expect(client.setDirectRoutes).toHaveBeenCalledTimes(2));
  const first = vi.mocked(client.setDirectRoutes).mock.calls[0]![0];
  const second = vi.mocked(client.setDirectRoutes).mock.calls[1]![0];
  expect(first).toMatchObject({
    projectId,
    teamId,
    expectedRevision: 9007199254740993n,
    mode: 'supervisor',
    supervisorAgentId: 'agent:remy',
  });
  expect(first.requestId).toMatch(/^[0-9a-f-]{36}$/);
  expect(second.requestId).toBe(first.requestId);
  expect(second.expectedRevision).toBe(first.expectedRevision);
  expect(await screen.findByText('Revision 9007199254740994')).toBeVisible();
});

it('refreshes on conflict and clears the confirm dialog', async () => {
  const client = mockClient({
    getDirectRoutes: vi
      .fn()
      .mockResolvedValueOnce(routes())
      .mockResolvedValueOnce(
        routes({ revision: 9007199254740995n, mode: 'supervisor', supervisorAgentId: 'agent:sage' }),
      ),
    setDirectRoutes: vi.fn(async () => {
      throw new ConnectError('conflict', Code.Aborted);
    }),
  });
  render(page({ client }));
  await screen.findByText('Current routing');
  fireEvent.click(screen.getByRole('radio', { name: /Supervisor/ }));
  fireEvent.change(screen.getByLabelText('Supervisor Agent'), { target: { value: 'agent:remy' } });
  fireEvent.click(screen.getByRole('button', { name: 'Review change' }));
  fireEvent.click(within(await screen.findByRole('dialog')).getByRole('button', { name: 'Confirm apply' }));
  await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
  expect(await screen.findByText('Revision 9007199254740995')).toBeVisible();
  const current = within(screen.getByRole('region', { name: 'Current direct routes' }));
  expect(current.getByText('Supervisor')).toBeVisible();
  expect(current.getByLabelText('agent:quinn to agent:sage, authorized')).toBeVisible();
  expect(client.getDirectRoutes).toHaveBeenCalledTimes(2);
  expect(screen.getByRole('alert')).toHaveTextContent('Direct routes changed');
});

it('fails closed on access loss and signs out when unauthenticated', async () => {
  const signedOut = vi.fn();
  const client = mockClient({
    getDirectRoutes: vi.fn(async () => {
      throw new ConnectError('gone', Code.Unauthenticated);
    }),
  });
  render(page({ client, onUnauthenticated: signedOut }));
  await waitFor(() => expect(signedOut).toHaveBeenCalledOnce());
  expect(screen.queryByText('Current routing')).toBeNull();
  expect(screen.queryByRole('region', { name: 'Authorized routes' })).toBeNull();
  expect(screen.queryByRole('radio')).toBeNull();
});

it('fails closed when permission is denied after load', async () => {
  const client = mockClient({
    getDirectRoutes: vi.fn(async () => {
      throw new ConnectError('denied', Code.PermissionDenied);
    }),
  });
  render(page({ client }));
  expect(await screen.findByRole('alert')).toHaveTextContent('do not have access');
  expect(screen.queryByRole('radio')).toBeNull();
});

it('picks the lead only from actual member IDs and rejects empty membership for supervisor', async () => {
  const client = mockClient();
  render(page({ client, memberIds: ['agent:remy'] }));
  await screen.findByText('Current routing');
  fireEvent.click(screen.getByRole('radio', { name: /Supervisor/ }));
  const select = screen.getByLabelText('Supervisor Agent');
  expect(within(select).getByRole('option', { name: 'agent:remy' })).toBeInTheDocument();
  expect(within(select).queryByRole('option', { name: 'agent:quinn' })).toBeNull();
});

it('does not offer apply when membership cannot supply a supervisor', async () => {
  const client = mockClient();
  render(page({ client, memberIds: [] }));
  await screen.findByText('Current routing');
  expect(screen.getByRole('status')).toHaveTextContent(/No current Team members/);
  expect(screen.queryByText(/agent:example/)).toBeNull();
  fireEvent.click(screen.getByRole('radio', { name: /Supervisor/ }));
  expect(screen.getByText(/no members to choose as supervisor/i)).toBeVisible();
  expect(screen.getByRole('button', { name: 'Review change' })).toBeDisabled();
  expect(client.setDirectRoutes).not.toHaveBeenCalled();
});

it('drops stale team scope when the project or team changes', async () => {
  const client = mockClient({
    getDirectRoutes: vi.fn(async (project, team) =>
      routes({
        revision: project === projectId ? 1n : 2n,
        mode: team === teamId ? 'mesh' : 'supervisor',
        supervisorAgentId: team === teamId ? '' : 'agent:remy',
      }),
    ),
  });
  const view = render(page({ client }));
  expect(await screen.findByText('Revision 1')).toBeVisible();
  view.rerender(page({ client, project: 'shop.us', team: 'billing.*' }));
  expect(await screen.findByText('Revision 2')).toBeVisible();
  const current = within(screen.getByRole('region', { name: 'Current direct routes' }));
  expect(current.getByText('Supervisor')).toBeVisible();
  expect(current.getByLabelText('agent:quinn to agent:remy, authorized')).toBeVisible();
  expect(client.getDirectRoutes).toHaveBeenCalledWith('shop.us', 'billing.*', expect.any(AbortSignal));
});

it('clears the editor when set loses access', async () => {
  const signedOut = vi.fn();
  const client = mockClient({
    setDirectRoutes: vi.fn(async () => {
      throw new ConnectError('expired', Code.Unauthenticated);
    }),
  });
  render(page({ client, onUnauthenticated: signedOut }));
  await screen.findByText('Current routing');
  fireEvent.click(screen.getByRole('radio', { name: /Supervisor/ }));
  fireEvent.change(screen.getByLabelText('Supervisor Agent'), { target: { value: 'agent:sage' } });
  fireEvent.click(screen.getByRole('button', { name: 'Review change' }));
  fireEvent.click(within(await screen.findByRole('dialog')).getByRole('button', { name: 'Confirm apply' }));
  await waitFor(() => expect(signedOut).toHaveBeenCalledOnce());
  expect(screen.queryByRole('dialog')).toBeNull();
  expect(screen.queryByText('Current routing')).toBeNull();
});
