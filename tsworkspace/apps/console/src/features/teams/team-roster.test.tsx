import { create, fromBinary, toBinary } from '@bufbuild/protobuf';
import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { teamChannel, teamCollaboration, teams } from '@trogonai/proto';
import { afterEach, expect, it, vi } from 'vitest';

import { ConsoleSessionTag } from '@/components/console-session';
import { DashboardCapabilities } from '@/components/dashboard-capabilities';
import { proxyAuthConfig, proxyIdentity } from '@/features/provider-settings/test-support';

import TeamRoster from './team-roster';

const projectId = 'shop.eu';
const teamId = 'checkout.*';
const route = window.location.origin + '/trogonai.teams.v1alpha1.TeamService/GetTeam';
const channelRoute = window.location.origin + '/trogonai.teams.v1alpha1.TeamChannelService/ListChannels';
const activityRoute = window.location.origin + '/trogonai.teams.v1alpha1.TeamCollaborationService/GetActivity';

function reply({
  id = teamId,
  project = projectId,
  revision = 9007199254740993n,
  members = ['agent:sol'],
  tenant = 'tenant-4',
} = {}) {
  const body = toBinary(
    teams.GetTeamResponseSchema,
    create(teams.GetTeamResponseSchema, {
      team: {
        revision,
        scope: { tenantId: { value: tenant }, projectId: { value: project }, teamId: { value: id } },
        memberIds: members.map((value) => ({ value })),
      },
    }),
  );
  return new Response(Uint8Array.from(body), { headers: { 'content-type': 'application/proto' } });
}

function activityReply() {
  const body = toBinary(
    teamCollaboration.GetActivityResponseSchema,
    create(teamCollaboration.GetActivityResponseSchema, { entries: [], canControl: false }),
  );
  return new Response(Uint8Array.from(body), { headers: { 'content-type': 'application/proto' } });
}

function fetchRoster(request: ReturnType<typeof vi.fn<typeof fetch>>) {
  return vi.fn<typeof fetch>(async (path, init) => {
    if (path === activityRoute) return activityReply();
    if (path === channelRoute)
      return new Response(new Uint8Array(), { headers: { 'content-type': 'application/proto' } });
    return request(path, init);
  });
}

function page(tag?: string) {
  return (
    <DashboardCapabilities value={new Set(['teams'])}>
      <ConsoleSessionTag value={tag}>
        <TeamRoster />
      </ConsoleSessionTag>
    </DashboardCapabilities>
  );
}

function change(name: string, value: string) {
  fireEvent.change(screen.getByRole('textbox', { name }), { target: { value } });
}

function submit(team = teamId) {
  change('Project ID', projectId);
  change('Team ID', team);
  fireEvent.click(screen.getByRole('button', { name: 'View roster' }));
}

afterEach(() => vi.unstubAllGlobals());

it('sends only the selected IDs over session-bound Connect and preserves the exact revision', async () => {
  const upstream = vi
    .fn<typeof fetch>()
    .mockResolvedValueOnce(reply())
    .mockResolvedValueOnce(reply({ members: [], revision: 9007199254740994n }));
  const request = fetchRoster(upstream);
  vi.stubGlobal('fetch', request);
  render(page('current'));
  expect(screen.getByRole('button', { name: 'View roster' })).toBeDisabled();
  expect(upstream).not.toHaveBeenCalled();
  submit();
  const list = await screen.findByRole('list', { name: 'Team members' });
  expect(within(list).getByText('agent:sol')).toBeVisible();
  expect(screen.getByText('Revision 9007199254740993')).toBeVisible();
  expect(screen.getByText('tenant-4')).toBeVisible();
  expect(await screen.findByText('No handoff activity for this team.')).toBeVisible();
  expect(await screen.findByText('No channels discovered for this team yet.')).toBeVisible();
  const channelInit = request.mock.calls.find(([path]) => path === channelRoute)?.[1];
  expect(new Headers(channelInit?.headers).get('trogonai-session')).toBe('current');
  expect(fromBinary(teamChannel.ListChannelsRequestSchema, channelInit?.body as Uint8Array)).toEqual(
    create(teamChannel.ListChannelsRequestSchema, {
      projectId: { value: projectId },
      teamId: { value: teamId },
      pageSize: 128,
    }),
  );
  expect(upstream).toHaveBeenCalledExactlyOnceWith(
    route,
    expect.objectContaining({
      method: 'POST',
      credentials: 'same-origin',
      mode: 'same-origin',
      cache: 'no-store',
      redirect: 'error',
    }),
  );
  const init = upstream.mock.calls[0][1]!;
  const headers = new Headers(init.headers);
  expect(headers.get('content-type')).toBe('application/proto');
  expect(headers.get('connect-protocol-version')).toBe('1');
  expect(headers.get('trogonai-session')).toBe('current');
  expect(headers.get('traceparent')).toMatch(/^00-[0-9a-f]{32}-[0-9a-f]{16}-01$/);
  expect(headers.has('authorization')).toBe(false);
  expect(fromBinary(teams.GetTeamRequestSchema, init.body as Uint8Array)).toEqual(
    create(teams.GetTeamRequestSchema, { projectId: { value: projectId }, teamId: { value: teamId } }),
  );
  fireEvent.click(screen.getByRole('button', { name: 'Refresh' }));
  expect(await screen.findByText('This team has no members.')).toBeVisible();
  expect(screen.getByText('Revision 9007199254740994')).toBeVisible();
  expect(screen.queryByText('agent:sol')).toBeNull();
});

it.each([
  [403, 'permission_denied', 'You do not have access'],
  [503, 'unavailable', 'roster is unavailable'],
  [404, 'not_found', 'No team found'],
  [401, 'unauthenticated', 'session is no longer valid'],
  [409, 'aborted', 'session is no longer valid'],
] as const)('removes the old roster when refresh returns %s', async (status, code, expected) => {
  const denial = Response.json(
    { code, message: 'internal details' },
    {
      status,
      headers: status === 409 ? { 'TrogonAI-Session': 'mismatch' } : {},
    },
  );
  const upstream = vi.fn<typeof fetch>().mockResolvedValueOnce(reply()).mockResolvedValueOnce(denial);
  const request = fetchRoster(upstream);
  vi.stubGlobal('fetch', request);
  render(page('current'));
  submit();
  await screen.findByText('agent:sol');
  fireEvent.click(screen.getByRole('button', { name: 'Refresh' }));
  expect(await screen.findByRole('alert')).toHaveTextContent(expected);
  expect(screen.queryByText('agent:sol')).toBeNull();
  expect(screen.queryByText(/internal details|Design preview/)).toBeNull();
  if (status === 409 || status === 401) expect(screen.queryByRole('textbox')).toBeNull();
  expect(upstream.mock.calls.filter(([path]) => path === route)).toHaveLength(2);
});

it.each([
  { project: 'other' },
  { id: 'other' },
  { tenant: '' },
  { revision: 0n },
  { members: ['agent:sol', 'agent:sol'] },
  { members: [''] },
])('rejects an invalid roster %o', async (invalid) => {
  vi.stubGlobal('fetch', fetchRoster(vi.fn<typeof fetch>().mockResolvedValueOnce(reply(invalid))));
  render(page('current'));
  submit();
  expect(await screen.findByRole('alert')).toHaveTextContent('could not be verified');
  expect(screen.queryByRole('list')).toBeNull();
});

it('cancels obsolete reads on ID changes and forgets the roster on session replacement', async () => {
  let finish!: (reply: Response) => void;
  const delayed = new Promise<Response>((resolve) => {
    finish = resolve;
  });
  const upstream = vi
    .fn<typeof fetch>()
    .mockReturnValueOnce(delayed)
    .mockResolvedValueOnce(reply({ id: 'shipping', members: ['agent:ada'] }));
  const request = fetchRoster(upstream);
  vi.stubGlobal('fetch', request);
  const view = render(page('first'));
  submit();
  await waitFor(() => expect(upstream).toHaveBeenCalledOnce());
  submit('shipping');
  expect(await screen.findByText('agent:ada')).toBeVisible();
  expect(upstream.mock.calls[0][1]?.signal?.aborted).toBe(true);
  await act(async () => finish(reply()));
  expect(screen.queryByText('agent:sol')).toBeNull();
  expect(screen.getByText('agent:ada')).toBeVisible();
  view.rerender(page('next'));
  expect(screen.queryByText('agent:ada')).toBeNull();
  expect(screen.getByLabelText('Team ID')).toHaveValue('');
  expect(upstream).toHaveBeenCalledTimes(2);
});

it('checks proxy identity and module access before loading a roster', async () => {
  const identity = proxyIdentity();
  const request = vi.fn<typeof fetch>(async (path) => {
    if (path === '/.well-known/trogonai-authentication') return Response.json(proxyAuthConfig);
    if (path === '/auth/session') return Response.json(identity);
    if (path === '/api/capabilities') return Response.json({ kind: 'DashboardFeatures', spec: { enabled: ['teams'] } });
    if (path === route) return reply();
    if (path === activityRoute) return activityReply();
    if (path === channelRoute)
      return new Response(new Uint8Array(), { headers: { 'content-type': 'application/proto' } });
    return new Response(null, { status: 404 });
  });
  vi.stubGlobal('fetch', request);
  render(page());
  expect(await screen.findByText('Console Viewer')).toBeVisible();
  expect(screen.getByRole('button', { name: 'Sign out' })).toBeVisible();
  submit();
  expect(await screen.findByText('agent:sol')).toBeVisible();
  const headers = new Headers(request.mock.calls.find(([path]) => path === route)?.[1]?.headers);
  expect(headers.get('trogonai-session')).toBe(identity.sessionTag);
});

it('never reads a roster without the teams capability', () => {
  const request = vi.fn<typeof fetch>();
  vi.stubGlobal('fetch', request);
  render(<TeamRoster />);
  expect(screen.getByRole('alert')).toHaveTextContent('unavailable');
  expect(screen.queryByRole('textbox')).toBeNull();
  expect(request).not.toHaveBeenCalled();
});

it('links only to enabled Console modules', () => {
  render(
    <DashboardCapabilities value={new Set(['teams', 'workflows', 'provider-settings'])}>
      <ConsoleSessionTag value="current">
        <TeamRoster />
      </ConsoleSessionTag>
    </DashboardCapabilities>,
  );
  expect(screen.getByRole('link', { name: 'Workflows' })).toHaveAttribute('href', '/workflows');
  expect(screen.getByRole('link', { name: 'Provider settings' })).toHaveAttribute('href', '/provider-settings');
  expect(screen.queryByRole('link', { name: 'Board' })).toBeNull();
});

it('edits direct routes through the signed admin view and sends only the selected member and scope', async () => {
  const get = activityRoute.replace('GetActivity', 'GetDirectRoutes');
  const set = activityRoute.replace('GetActivity', 'SetDirectRoutes');
  const request = vi.fn<typeof fetch>(async (path) => {
    const proto = (body: Uint8Array) =>
      new Response(Uint8Array.from(body), { headers: { 'content-type': 'application/proto' } });
    if (path === route) return reply({ members: ['agent:quinn', 'agent:remy'] });
    if (path === channelRoute) return proto(new Uint8Array());
    if (path === activityRoute) {
      const schema = teamCollaboration.GetActivityResponseSchema;
      return proto(toBinary(schema, create(schema, { canControl: true })));
    }
    if (path === get) {
      const schema = teamCollaboration.GetDirectRoutesResponseSchema;
      return proto(toBinary(schema, create(schema, { revision: 1n, mode: 'mesh' })));
    }
    if (path === set) {
      const schema = teamCollaboration.SetDirectRoutesResponseSchema;
      return proto(
        toBinary(
          schema,
          create(schema, {
            revision: 2n,
            mode: 'supervisor',
            supervisorAgentId: { value: 'agent:remy' },
          }),
        ),
      );
    }
    throw new Error('Unexpected request');
  });
  vi.stubGlobal('fetch', request);
  render(page('admin'));
  submit();
  fireEvent.click(await screen.findByRole('radio', { name: /Supervisor/ }));
  fireEvent.change(screen.getByLabelText('Supervisor Agent'), { target: { value: 'agent:remy' } });
  fireEvent.click(screen.getByRole('button', { name: 'Review change' }));
  fireEvent.click(await screen.findByRole('button', { name: 'Confirm apply' }));
  expect(await screen.findByText('Revision 2')).toBeVisible();
  for (const endpoint of [get, set]) {
    const init = request.mock.calls.find(([path]) => path === endpoint)?.[1];
    expect(new Headers(init?.headers).get('trogonai-session')).toBe('admin');
    expect(new Headers(init?.headers).has('authorization')).toBe(false);
    if (endpoint === set) {
      const command = fromBinary(teamCollaboration.SetDirectRoutesRequestSchema, init?.body as Uint8Array);
      expect(command).toEqual(
        create(teamCollaboration.SetDirectRoutesRequestSchema, {
          projectId: { value: projectId },
          teamId: { value: teamId },
          expectedRevision: 1n,
          requestId: command.requestId,
          mode: 'supervisor',
          supervisorAgentId: { value: 'agent:remy' },
        }),
      );
      expect(command.requestId).toBeTruthy();
    }
  }
});
