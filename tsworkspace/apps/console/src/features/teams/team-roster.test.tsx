import { create, fromBinary, toBinary } from '@bufbuild/protobuf';
import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { teams } from '@trogonai/proto';
import { afterEach, expect, it, vi } from 'vitest';

import { ConsoleSessionTag } from '@/components/console-session';
import { DashboardCapabilities } from '@/components/dashboard-capabilities';
import { proxyAuthConfig, proxyIdentity } from '@/features/provider-settings/test-support';

import TeamRoster from './team-roster';

const projectId = 'shop.eu';
const teamId = 'checkout.*';
const route = window.location.origin + '/trogonai.teams.v1alpha1.TeamService/GetTeam';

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
  const request = vi
    .fn<typeof fetch>()
    .mockResolvedValueOnce(reply())
    .mockResolvedValueOnce(reply({ members: [], revision: 9007199254740994n }));
  vi.stubGlobal('fetch', request);
  render(page('current'));
  expect(screen.getByRole('button', { name: 'View roster' })).toBeDisabled();
  expect(request).not.toHaveBeenCalled();
  submit();
  const list = await screen.findByRole('list', { name: 'Team members' });
  expect(within(list).getByText('agent:sol')).toBeVisible();
  expect(screen.getByText('Revision 9007199254740993')).toBeVisible();
  expect(screen.getByText('tenant-4')).toBeVisible();
  expect(request).toHaveBeenCalledExactlyOnceWith(
    route,
    expect.objectContaining({
      method: 'POST',
      credentials: 'same-origin',
      mode: 'same-origin',
      cache: 'no-store',
      redirect: 'error',
    }),
  );
  const init = request.mock.calls[0][1]!;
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
  const request = vi.fn<typeof fetch>().mockResolvedValueOnce(reply()).mockResolvedValueOnce(denial);
  vi.stubGlobal('fetch', request);
  render(page('current'));
  submit();
  await screen.findByText('agent:sol');
  fireEvent.click(screen.getByRole('button', { name: 'Refresh' }));
  expect(await screen.findByRole('alert')).toHaveTextContent(expected);
  expect(screen.queryByText('agent:sol')).toBeNull();
  expect(screen.queryByText(/internal details|Design preview/)).toBeNull();
  if (status === 409 || status === 401) expect(screen.queryByRole('textbox')).toBeNull();
  expect(request).toHaveBeenCalledTimes(2);
});

it.each([
  { project: 'other' },
  { id: 'other' },
  { tenant: '' },
  { revision: 0n },
  { members: ['agent:sol', 'agent:sol'] },
  { members: [''] },
])('rejects an invalid roster %o', async (invalid) => {
  vi.stubGlobal('fetch', vi.fn<typeof fetch>().mockResolvedValueOnce(reply(invalid)));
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
  const request = vi
    .fn<typeof fetch>()
    .mockReturnValueOnce(delayed)
    .mockResolvedValueOnce(reply({ id: 'shipping', members: ['agent:ada'] }));
  vi.stubGlobal('fetch', request);
  const view = render(page('first'));
  submit();
  await waitFor(() => expect(request).toHaveBeenCalledOnce());
  submit('shipping');
  expect(await screen.findByText('agent:ada')).toBeVisible();
  expect(request.mock.calls[0][1]?.signal?.aborted).toBe(true);
  await act(async () => finish(reply()));
  expect(screen.queryByText('agent:sol')).toBeNull();
  expect(screen.getByText('agent:ada')).toBeVisible();
  view.rerender(page('next'));
  expect(screen.queryByText('agent:ada')).toBeNull();
  expect(screen.getByLabelText('Team ID')).toHaveValue('');
  expect(request).toHaveBeenCalledTimes(2);
});

it('checks proxy identity and module access before loading a roster', async () => {
  const identity = proxyIdentity();
  const request = vi.fn<typeof fetch>(async (path) => {
    if (path === '/.well-known/trogonai-authentication') return Response.json(proxyAuthConfig);
    if (path === '/auth/session') return Response.json(identity);
    if (path === '/api/capabilities') return Response.json({ kind: 'DashboardFeatures', spec: { enabled: ['teams'] } });
    if (path === route) return reply();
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
