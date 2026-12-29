import { create, fromBinary, toBinary } from '@bufbuild/protobuf';
import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { teamChannel, teamCollaboration, teams } from '@trogonai/proto';
import { afterEach, expect, it, vi } from 'vitest';

import { ConsoleSessionTag } from '@/components/console-session';
import { DashboardCapabilities } from '@/components/dashboard-capabilities';
import { proxyAuthConfig, proxyIdentity } from '@/features/provider-settings/test-support';

import TeamRoster, { rosterRefresh } from './team-roster';

const projectId = 'shop.eu';
const teamId = 'checkout.*';
const pollMs = 30;
const route = window.location.origin + '/trogonai.teams.v1alpha1.TeamService/GetTeam';
const channelRoute = window.location.origin + '/trogonai.teams.v1alpha1.TeamChannelService/ListChannels';
const activityRoute = window.location.origin + '/trogonai.teams.v1alpha1.TeamCollaborationService/GetActivity';
const directRoutesRoute = activityRoute.replace('GetActivity', 'GetDirectRoutes');
const historyRoute = activityRoute.replace('GetActivity', 'GetHandoffHistory');
const setDirectRoutesRoute = activityRoute.replace('GetActivity', 'SetDirectRoutes');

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

function page(tag?: string, manage = false) {
  return (
    <DashboardCapabilities value={new Set(manage ? ['teams', 'team-membership'] : ['teams'])}>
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

afterEach(() => {
  rosterRefresh.intervalMs = 5_000;
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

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
  rosterRefresh.intervalMs = 60_000;
  const request = vi.fn<typeof fetch>(async (path) => {
    const proto = (body: Uint8Array) =>
      new Response(Uint8Array.from(body), { headers: { 'content-type': 'application/proto' } });
    if (path === route) return reply({ members: ['agent:quinn', 'agent:remy'] });
    if (path === channelRoute) return proto(new Uint8Array());
    if (path === activityRoute) {
      const schema = teamCollaboration.GetActivityResponseSchema;
      return proto(toBinary(schema, create(schema, { canControl: true })));
    }
    if (path === directRoutesRoute) {
      const schema = teamCollaboration.GetDirectRoutesResponseSchema;
      return proto(toBinary(schema, create(schema, { revision: 1n, mode: 'mesh' })));
    }
    if (path === setDirectRoutesRoute) {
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
  for (const endpoint of [directRoutesRoute, setDirectRoutesRoute]) {
    const init = request.mock.calls.find(([path]) => path === endpoint)?.[1];
    expect(new Headers(init?.headers).get('trogonai-session')).toBe('admin');
    expect(new Headers(init?.headers).has('authorization')).toBe(false);
    if (endpoint === setDirectRoutesRoute) {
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

it('opens saved member-route history over signed Connect without writing and hides it when access ends', async () => {
  rosterRefresh.intervalMs = 60_000;
  let denyRoutes = false;
  const members = ['agent:quinn', 'agent:remy', 'agent:sage'];
  const request = vi.fn<typeof fetch>(async (path) => {
    const proto = (body: Uint8Array) =>
      new Response(Uint8Array.from(body), { headers: { 'content-type': 'application/proto' } });
    if (path === route) return reply({ members });
    if (path === channelRoute) return proto(new Uint8Array());
    if (path === activityRoute) {
      const schema = teamCollaboration.GetActivityResponseSchema;
      return proto(
        toBinary(
          schema,
          create(schema, {
            canControl: true,
            entries: [
              {
                handoffId: 'blocked-in',
                senderAgentId: 'agent:sage',
                recipientAgentId: 'agent:remy',
                status: 'retired',
                replyTo: '',
                revision: 9007199254740993n,
                timestampMs: 1_700_000_000_050n,
              },
              {
                handoffId: 'blocked-out',
                senderAgentId: 'agent:remy',
                recipientAgentId: 'agent:sage',
                status: 'cancelled',
                replyTo: '',
                revision: 9007199254740994n,
                timestampMs: 1_700_000_000_100n,
              },
            ],
          }),
        ),
      );
    }
    if (path === directRoutesRoute) {
      if (denyRoutes) return Response.json({ code: 'permission_denied' }, { status: 403 });
      const schema = teamCollaboration.GetDirectRoutesResponseSchema;
      return proto(
        toBinary(
          schema,
          create(schema, {
            revision: 1n,
            mode: 'supervisor',
            supervisorAgentId: { value: 'agent:quinn' },
          }),
        ),
      );
    }
    if (path === historyRoute) {
      const schema = teamCollaboration.GetHandoffHistoryResponseSchema;
      return proto(toBinary(schema, create(schema, { decisions: [], nextBeforeRevision: 0n })));
    }
    throw new Error('Unexpected request');
  });
  vi.stubGlobal('fetch', request);
  render(page('admin'));
  submit();

  const memberRoutes = () => screen.getByRole('region', { name: 'Member routes' });
  const region = await screen.findByRole('region', { name: 'Member routes' });
  fireEvent.change(within(region).getByLabelText('Team member'), { target: { value: 'agent:remy' } });
  expect(within(memberRoutes()).getByText('Blocked by saved routes')).toBeVisible();

  fireEvent.click(screen.getByRole('radio', { name: /Mesh/ }));
  expect(screen.getByRole('radio', { name: /Mesh/ })).toBeChecked();
  expect(within(memberRoutes()).getByText('Blocked by saved routes')).toBeVisible();
  expect(request.mock.calls.some(([path]) => path === setDirectRoutesRoute)).toBe(false);

  fireEvent.click(within(memberRoutes()).getByRole('button', { name: 'Open latest incoming from agent:sage' }));
  await waitFor(() => expect(request.mock.calls.some(([path]) => path === historyRoute)).toBe(true));
  fireEvent.click(within(memberRoutes()).getByRole('button', { name: 'Open latest outgoing to agent:sage' }));
  await waitFor(() => {
    const ids = request.mock.calls
      .filter(([path]) => path === historyRoute)
      .map(
        ([, init]) => fromBinary(teamCollaboration.GetHandoffHistoryRequestSchema, init?.body as Uint8Array).handoffId,
      );
    expect(ids).toEqual(['blocked-in', 'blocked-out']);
  });
  for (const [, init] of request.mock.calls.filter(([path]) => path === historyRoute)) {
    const headers = new Headers(init?.headers);
    expect(headers.get('trogonai-session')).toBe('admin');
    expect(headers.has('authorization')).toBe(false);
    const body = fromBinary(teamCollaboration.GetHandoffHistoryRequestSchema, init?.body as Uint8Array);
    expect(body).toEqual(
      create(teamCollaboration.GetHandoffHistoryRequestSchema, {
        projectId: { value: projectId },
        teamId: { value: teamId },
        handoffId: body.handoffId,
      }),
    );
  }
  expect(request.mock.calls.some(([path]) => path === setDirectRoutesRoute)).toBe(false);

  denyRoutes = true;
  fireEvent.click(screen.getByRole('button', { name: 'Refresh routes' }));
  expect(await screen.findByRole('alert')).toHaveTextContent('do not have access to direct message routing');
  expect(screen.queryByRole('region', { name: 'Member routes' })).toBeNull();
  expect(request.mock.calls.some(([path]) => path === setDirectRoutesRoute)).toBe(false);
});

it('polls GetTeam while visible and updates membership without overlapping reads', async () => {
  rosterRefresh.intervalMs = pollMs;
  const visibility = vi.spyOn(document, 'visibilityState', 'get').mockReturnValue('visible');
  let release!: (response: Response) => void;
  const held = new Promise<Response>((resolve) => {
    release = resolve;
  });
  const upstream = vi
    .fn<typeof fetch>()
    .mockResolvedValueOnce(reply({ members: ['agent:sol'] }))
    .mockReturnValueOnce(held)
    .mockImplementation(async () => reply({ members: ['agent:ada'], revision: 9007199254740994n }));
  const request = fetchRoster(upstream);
  vi.stubGlobal('fetch', request);
  render(page('current'));
  submit();
  expect(await screen.findByText('agent:sol')).toBeVisible();
  await waitFor(() => expect(upstream).toHaveBeenCalledTimes(2));
  await act(() => new Promise((resolve) => setTimeout(resolve, pollMs * 3)));
  expect(upstream).toHaveBeenCalledTimes(2);
  release(reply({ members: ['agent:ada'], revision: 9007199254740994n }));
  expect(await screen.findByText('agent:ada')).toBeVisible();
  expect(screen.queryByText('agent:sol')).toBeNull();
  expect(screen.getByText('Revision 9007199254740994')).toBeVisible();

  const callsWhileVisible = upstream.mock.calls.length;
  visibility.mockReturnValue('hidden');
  fireEvent(document, new Event('visibilitychange'));
  await act(() => new Promise((resolve) => setTimeout(resolve, pollMs * 3)));
  expect(upstream).toHaveBeenCalledTimes(callsWhileVisible);
  visibility.mockReturnValue('visible');
  fireEvent(document, new Event('visibilitychange'));
  await waitFor(() => expect(upstream.mock.calls.length).toBeGreaterThan(callsWhileVisible));
});

it('hides the roster when a visible poll loses access', async () => {
  rosterRefresh.intervalMs = pollMs;
  vi.spyOn(document, 'visibilityState', 'get').mockReturnValue('visible');
  const upstream = vi
    .fn<typeof fetch>()
    .mockResolvedValueOnce(reply())
    .mockResolvedValueOnce(Response.json({ code: 'permission_denied' }, { status: 403 }));
  const request = fetchRoster(upstream);
  vi.stubGlobal('fetch', request);
  render(page('current'));
  submit();
  await screen.findByText('agent:sol');
  expect(await screen.findByRole('alert')).toHaveTextContent('do not have access');
  expect(screen.queryByText('agent:sol')).toBeNull();
  expect(screen.queryByRole('list', { name: 'Team members' })).toBeNull();
  expect(screen.queryByText('No handoff activity for this team.')).toBeNull();
  await act(() => new Promise((resolve) => setTimeout(resolve, pollMs * 3)));
  expect(upstream.mock.calls.filter(([path]) => path === route)).toHaveLength(2);
});

it('stops reading the roster when the activity session expires', async () => {
  rosterRefresh.intervalMs = pollMs;
  const request = vi.fn<typeof fetch>(async (path) => {
    if (path === route) return reply();
    if (path === activityRoute) return Response.json({ code: 'unauthenticated' }, { status: 401 });
    return new Response(new Uint8Array(), { headers: { 'content-type': 'application/proto' } });
  });
  vi.stubGlobal('fetch', request);
  render(page('current'));
  submit();
  expect(await screen.findByRole('alert')).toHaveTextContent('session is no longer valid');
  const calls = request.mock.calls.length;
  await act(() => new Promise((resolve) => setTimeout(resolve, pollMs * 3)));
  expect(request).toHaveBeenCalledTimes(calls);
});

it('keeps an open direct-route draft across an unchanged roster poll', async () => {
  rosterRefresh.intervalMs = pollMs;
  vi.spyOn(document, 'visibilityState', 'get').mockReturnValue('visible');
  let rosterReads = 0;
  const request = vi.fn<typeof fetch>(async (path) => {
    const proto = (body: Uint8Array) =>
      new Response(Uint8Array.from(body), { headers: { 'content-type': 'application/proto' } });
    if (path === route) {
      rosterReads++;
      return reply({
        members: ['agent:quinn', 'agent:remy'],
        revision: 9007199254740993n,
      });
    }
    if (path === channelRoute) return proto(new Uint8Array());
    if (path === activityRoute) {
      const schema = teamCollaboration.GetActivityResponseSchema;
      return proto(toBinary(schema, create(schema, { canControl: true })));
    }
    if (path === directRoutesRoute) {
      const schema = teamCollaboration.GetDirectRoutesResponseSchema;
      return proto(toBinary(schema, create(schema, { revision: 1n, mode: 'mesh' })));
    }
    throw new Error('Unexpected request');
  });
  vi.stubGlobal('fetch', request);
  render(page('admin'));
  submit();
  fireEvent.click(await screen.findByRole('radio', { name: /Supervisor/ }));
  fireEvent.change(screen.getByLabelText('Supervisor Agent'), { target: { value: 'agent:remy' } });
  expect(screen.getByLabelText('Supervisor Agent')).toHaveValue('agent:remy');
  const readsAfterEdit = rosterReads;
  await waitFor(() => expect(rosterReads).toBeGreaterThan(readsAfterEdit));
  expect(screen.getByText('Revision 9007199254740993')).toBeVisible();
  expect(screen.getByRole('radio', { name: /Supervisor/ })).toBeChecked();
  expect(screen.getByLabelText('Supervisor Agent')).toHaveValue('agent:remy');
});

it('clears member-scoped direct-route drafts when membership changes on poll', async () => {
  rosterRefresh.intervalMs = pollMs;
  vi.spyOn(document, 'visibilityState', 'get').mockReturnValue('visible');
  let changed = false;
  const request = vi.fn<typeof fetch>(async (path) => {
    const proto = (body: Uint8Array) =>
      new Response(Uint8Array.from(body), { headers: { 'content-type': 'application/proto' } });
    if (path === route) {
      return !changed
        ? reply({ members: ['agent:quinn', 'agent:remy'] })
        : reply({ members: ['agent:ada', 'agent:remy'], revision: 9007199254740994n });
    }
    if (path === channelRoute) return proto(new Uint8Array());
    if (path === activityRoute) {
      const schema = teamCollaboration.GetActivityResponseSchema;
      return proto(toBinary(schema, create(schema, { canControl: true })));
    }
    if (path === directRoutesRoute) {
      const schema = teamCollaboration.GetDirectRoutesResponseSchema;
      return proto(toBinary(schema, create(schema, { revision: 1n, mode: 'mesh' })));
    }
    throw new Error('Unexpected request');
  });
  vi.stubGlobal('fetch', request);
  render(page('admin'));
  submit();
  fireEvent.click(await screen.findByRole('radio', { name: /Supervisor/ }));
  fireEvent.change(screen.getByLabelText('Supervisor Agent'), { target: { value: 'agent:quinn' } });
  expect(screen.getByLabelText('Supervisor Agent')).toHaveValue('agent:quinn');
  changed = true;
  expect(await screen.findByText('agent:ada')).toBeVisible();
  expect(screen.queryByText('agent:quinn')).toBeNull();
  expect(screen.getByRole('radio', { name: /Mesh/ })).toBeChecked();
  expect(screen.queryByLabelText('Supervisor Agent')).toBeNull();
});

it('only offers creation for an opted-in missing team and rereads after the signed change', async () => {
  const createRoute = route.replace('GetTeam', 'CreateTeam');
  const upstream = vi
    .fn<typeof fetch>()
    .mockResolvedValueOnce(Response.json({ code: 'not_found' }, { status: 404 }))
    .mockResolvedValueOnce(reply({ revision: 1n, members: [] }))
    .mockResolvedValueOnce(reply({ revision: 2n, members: ['agent:sol'] }));
  vi.stubGlobal('fetch', fetchRoster(upstream));
  render(page('admin', true));
  submit();
  fireEvent.click(await screen.findByRole('button', { name: 'Review create team' }));
  const review = within(await screen.findByRole('dialog'));
  expect(upstream).toHaveBeenCalledOnce();
  fireEvent.click(review.getByRole('button', { name: 'Confirm create' }));
  expect(await screen.findByText('Revision 2')).toBeVisible();
  expect(screen.getByText('agent:sol')).toBeVisible();
  expect(screen.getAllByRole('list', { name: 'Team members' })).toHaveLength(1);
  expect(upstream.mock.calls.map(([url]) => url)).toEqual([route, createRoute, route]);
  expect(new Headers(upstream.mock.calls[1]?.[1]?.headers).get('trogonai-session')).toBe('admin');
});

it.each([
  [false, 404, 'not_found'],
  [true, 403, 'permission_denied'],
  [true, 503, 'unavailable'],
] as const)('withholds membership edits with capability %s and response %s', async (manage, status, code) => {
  vi.stubGlobal('fetch', fetchRoster(vi.fn<typeof fetch>().mockResolvedValueOnce(Response.json({ code }, { status }))));
  render(page('viewer', manage));
  submit();
  await screen.findByRole('alert');
  expect(screen.queryByText('Team membership')).toBeNull();
  expect(screen.queryByRole('button', { name: 'Review create team' })).toBeNull();
});

it('closes a removal review after a rejoin even when the member list is identical', async () => {
  rosterRefresh.intervalMs = pollMs;
  let rejoined = false;
  const upstream = vi.fn<typeof fetch>(async () => reply({ revision: rejoined ? 9n : 7n }));
  vi.stubGlobal('fetch', fetchRoster(upstream));
  render(page('admin', true));
  submit();
  fireEvent.click(await screen.findByRole('button', { name: 'Review remove' }));
  await screen.findByRole('dialog');
  rejoined = true;
  expect(await screen.findByText('Revision 9')).toBeVisible();
  await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
  expect(screen.getByText(/previous draft was discarded/)).toBeVisible();
  expect(upstream.mock.calls.every(([url]) => url === route)).toBe(true);
});

it('keeps the member graph within the signed activity, saved routes and joined channel page', async () => {
  const read = channelRoute.replace('ListChannels', 'ReadChannel');
  let denyChannel = false;
  let denyRoutes = false;
  let removed = false;
  const proto = (body: Uint8Array) =>
    new Response(Uint8Array.from(body), { headers: { 'content-type': 'application/proto' } });
  const denied = () => Response.json({ code: 'permission_denied' }, { status: 403 });
  const request = vi.fn<typeof fetch>(async (path) => {
    if (path === route)
      return reply({ members: removed ? ['lead'] : ['lead', 'reviewer'], revision: removed ? 4n : 3n });
    if (path === activityRoute) {
      const schema = teamCollaboration.GetActivityResponseSchema;
      const entry = {
        senderAgentId: 'lead',
        recipientAgentId: 'reviewer',
        status: 'accepted',
        revision: 1n,
        timestampMs: 100n,
      };
      return proto(
        toBinary(
          schema,
          create(schema, {
            canControl: true,
            agents: [
              {
                agentId: 'reviewer',
                agentRevision: 1n,
                availability: 'ready',
                expiresAtMs: BigInt(Date.now() + 60000),
                deliveryCapability: 'on_user_prompt',
              },
            ],
            entries: [
              { ...entry, handoffId: 'sent' },
              { ...entry, handoffId: 'answer', senderAgentId: 'reviewer', recipientAgentId: 'lead', replyTo: 'sent' },
              { ...entry, handoffId: 'old', recipientAgentId: 'former' },
            ],
          }),
        ),
      );
    }
    if (path === directRoutesRoute) {
      if (denyRoutes) return denied();
      const schema = teamCollaboration.GetDirectRoutesResponseSchema;
      return proto(
        toBinary(schema, create(schema, { revision: 1n, mode: 'supervisor', supervisorAgentId: { value: 'lead' } })),
      );
    }
    if (path === channelRoute) return proto(new Uint8Array());
    if (path === read) {
      if (denyChannel) return denied();
      const schema = teamChannel.ReadChannelResponseSchema;
      return proto(
        toBinary(
          schema,
          create(schema, {
            revision: 2n,
            joined: true,
            cursor: 1n,
            posts: [
              {
                revision: 2n,
                messageId: 'm1',
                sender: 'person:pat',
                text: 'Channel body',
                mentions: ['agent:reviewer'],
              },
            ],
          }),
        ),
      );
    }
    if (path === historyRoute) {
      const schema = teamCollaboration.GetHandoffHistoryResponseSchema;
      return proto(toBinary(schema, create(schema, { decisions: [] })));
    }
    throw new Error('Unexpected request');
  });
  vi.stubGlobal('fetch', request);
  const view = render(page('signed'));
  submit();
  fireEvent.click(await screen.findByText('Member graph'));
  const graph = () => within(screen.getByRole('region', { name: 'Member flow' }));
  const focus = (value: string) => fireEvent.change(graph().getByLabelText('Focus member'), { target: { value } });
  focus('reviewer');
  expect(await graph().findByText('Ready')).toBeVisible();
  expect(graph().queryByText('former')).toBeNull();
  expect(await graph().findByText(/Via/)).toHaveTextContent('Via lead only');
  fireEvent.click(screen.getByRole('radio', { name: /Mesh/ }));
  expect(graph().getByText(/Via/)).toHaveTextContent('Via lead only');
  expect(request.mock.calls.some(([path]) => path === read)).toBe(false);
  change('Channel ID', 'design');
  fireEvent.click(screen.getByRole('button', { name: 'Read channel' }));
  const channel = await graph().findByRole('button', { name: /Open channel design, 0 posts, 1 mention/ });
  expect(graph().queryByText(/Channel body|person:pat/)).toBeNull();
  fireEvent.click(channel);
  expect(screen.getByRole('list', { name: 'Channel posts' })).toHaveFocus();
  focus('lead');
  expect(graph().queryByRole('button', { name: /Open channel/ })).toBeNull();
  focus('reviewer');
  expect(graph().getByRole('button', { name: /Open channel/ })).toBeVisible();
  for (const direction of ['incoming', 'outgoing']) {
    fireEvent.click(graph().getByRole('button', { name: new RegExp('Inspect latest ' + direction) }));
    await waitFor(() =>
      expect(request.mock.calls.filter(([path]) => path === historyRoute)).toHaveLength(
        direction === 'incoming' ? 1 : 2,
      ),
    );
  }
  expect(
    request.mock.calls
      .filter(([path]) => path === historyRoute)
      .map(
        ([, init]) => fromBinary(teamCollaboration.GetHandoffHistoryRequestSchema, init?.body as Uint8Array).handoffId,
      ),
  ).toEqual(['sent', 'answer']);
  denyRoutes = true;
  fireEvent.click(screen.getByRole('button', { name: 'Refresh routes' }));
  await screen.findByText(/do not have access to direct message routing/);
  expect(graph().queryByText(/Saved routes ·/)).toBeNull();
  expect(graph().getByRole('button', { name: /Open channel/ })).toBeVisible();
  denyChannel = true;
  fireEvent.click(screen.getByRole('button', { name: 'Refresh channel' }));
  await waitFor(() => expect(graph().queryByRole('button', { name: /Open channel/ })).toBeNull());
  removed = true;
  fireEvent.click(screen.getByRole('button', { name: 'Refresh' }));
  await screen.findByText('Revision 4');
  expect(screen.queryByRole('region', { name: 'Member flow' })).toBeNull();
  fireEvent.click(await screen.findByText('Member graph'));
  expect(graph().queryByText('reviewer')).toBeNull();
  expect(graph().queryByRole('button', { name: /Inspect latest/ })).toBeNull();
  view.rerender(page('other'));
  expect(screen.queryByRole('region', { name: 'Member flow' })).toBeNull();
  expect(request.mock.calls.every(([, init]) => new Headers(init?.headers).get('trogonai-session') === 'signed')).toBe(
    true,
  );
});
