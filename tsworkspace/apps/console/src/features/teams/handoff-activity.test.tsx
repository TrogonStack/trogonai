import { create, fromBinary, toBinary } from '@bufbuild/protobuf';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { teamCollaboration } from '@trogonai/proto';
import { afterEach, expect, it, vi } from 'vitest';

import { HandoffActivityPanel } from './handoff-activity';

const projectId = 'shop.eu';
const teamId = 'checkout.*';
const activityRoute = window.location.origin + '/trogonai.teams.v1alpha1.TeamCollaborationService/GetActivity';
const controlRoute = window.location.origin + '/trogonai.teams.v1alpha1.TeamCollaborationService/ControlHandoff';

function entry({
  handoffId = 'handoff-1',
  senderAgentId = 'agent:quinn',
  recipientAgentId = 'agent:remy',
  status = 'queued',
  replyTo = 'msg-9',
  revision = 9007199254740993n,
  timestampMs = 1_700_000_000_000n,
} = {}) {
  return { handoffId, senderAgentId, recipientAgentId, status, replyTo, revision, timestampMs };
}

function activityReply({
  entries = [entry()],
  canControl = true,
}: {
  entries?: ReturnType<typeof entry>[];
  canControl?: boolean;
} = {}) {
  const body = toBinary(
    teamCollaboration.GetActivityResponseSchema,
    create(teamCollaboration.GetActivityResponseSchema, { entries, canControl }),
  );
  return new Response(Uint8Array.from(body), { headers: { 'content-type': 'application/proto' } });
}

function controlReply(value = entry({ status: 'paused', revision: 9007199254740994n })) {
  const body = toBinary(
    teamCollaboration.ControlHandoffResponseSchema,
    create(teamCollaboration.ControlHandoffResponseSchema, { entry: value }),
  );
  return new Response(Uint8Array.from(body), { headers: { 'content-type': 'application/proto' } });
}

function page(onUnauthenticated = vi.fn()) {
  return (
    <QueryClientProvider client={new QueryClient()}>
      <HandoffActivityPanel project={projectId} teamId={teamId} tag="current" onUnauthenticated={onUnauthenticated} />
    </QueryClientProvider>
  );
}

afterEach(() => vi.unstubAllGlobals());

it('loads activity over session-bound Connect without private bodies or browser credentials', async () => {
  const request = vi.fn<typeof fetch>().mockResolvedValueOnce(activityReply());
  vi.stubGlobal('fetch', request);
  render(page());
  const list = await screen.findByRole('list', { name: 'Handoff activity' });
  expect(within(list).getByText('handoff-1')).toBeVisible();
  expect(within(list).getByText('queued')).toBeVisible();
  expect(within(list).getByText(/agent:quinn/)).toBeVisible();
  expect(within(list).getByText(/agent:remy/)).toBeVisible();
  expect(within(list).getByText(/msg-9/)).toBeVisible();
  expect(screen.getByRole('button', { name: 'Pause' })).toBeVisible();
  expect(screen.getByRole('button', { name: 'Cancel' })).toBeVisible();
  expect(request).toHaveBeenCalledExactlyOnceWith(
    activityRoute,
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
  expect(headers.has('authorization')).toBe(false);
  expect(fromBinary(teamCollaboration.GetActivityRequestSchema, init.body as Uint8Array)).toEqual(
    create(teamCollaboration.GetActivityRequestSchema, {
      projectId: { value: projectId },
      teamId: { value: teamId },
    }),
  );
});

it.each([
  ['accepted', ['Pause', 'Cancel']],
  ['queued', ['Pause', 'Cancel']],
  ['paused', ['Resume', 'Cancel']],
  ['completed', []],
  ['cancelled', []],
] as const)('offers controls only for actionable %s handoffs', async (status, labels) => {
  vi.stubGlobal('fetch', vi.fn<typeof fetch>().mockResolvedValueOnce(activityReply({ entries: [entry({ status })] })));
  render(page());
  await screen.findByText('handoff-1');
  const offered = new Set<string>(labels);
  for (const label of ['Pause', 'Resume', 'Cancel']) {
    if (offered.has(label)) expect(screen.getByRole('button', { name: label })).toBeVisible();
    else expect(screen.queryByRole('button', { name: label })).toBeNull();
  }
});

it('hides controls when the viewer cannot control handoffs', async () => {
  vi.stubGlobal('fetch', vi.fn<typeof fetch>().mockResolvedValueOnce(activityReply({ canControl: false })));
  render(page());
  await screen.findByText('handoff-1');
  expect(screen.queryByRole('button', { name: 'Pause' })).toBeNull();
  expect(screen.queryByRole('button', { name: 'Cancel' })).toBeNull();
});

it('requires confirmation before pausing and reuses the request id on retry', async () => {
  const request = vi
    .fn<typeof fetch>()
    .mockResolvedValueOnce(activityReply())
    .mockResolvedValueOnce(Response.json({ code: 'unavailable', message: 'temporary' }, { status: 503 }))
    .mockResolvedValueOnce(controlReply())
    .mockResolvedValueOnce(activityReply({ entries: [entry({ status: 'paused', revision: 9007199254740994n })] }));
  vi.stubGlobal('fetch', request);
  render(page());
  await screen.findByText('handoff-1');
  fireEvent.click(screen.getByRole('button', { name: 'Pause' }));
  const dialog = within(await screen.findByRole('dialog'));
  expect(dialog.getByText(/9007199254740993/)).toBeVisible();
  expect(request.mock.calls.filter(([path]) => path === controlRoute)).toHaveLength(0);
  expect(dialog.getByRole('button', { name: 'Confirm pause' })).toBeDisabled();
  fireEvent.change(dialog.getByLabelText('Reason'), { target: { value: 'Check the release' } });
  await dialog.findByRole('button', { name: 'Confirm pause' }).then((button) => fireEvent.click(button));
  expect(await dialog.findByRole('alert')).toHaveTextContent('unavailable');
  await dialog.findByRole('button', { name: 'Confirm pause' }).then((button) => fireEvent.click(button));
  await waitFor(() => expect(request.mock.calls.filter(([path]) => path === controlRoute)).toHaveLength(2));
  const first = fromBinary(
    teamCollaboration.ControlHandoffRequestSchema,
    request.mock.calls.find(([path]) => path === controlRoute)![1]!.body as Uint8Array,
  );
  const second = fromBinary(
    teamCollaboration.ControlHandoffRequestSchema,
    request.mock.calls.filter(([path]) => path === controlRoute)[1][1]!.body as Uint8Array,
  );
  expect(first).toMatchObject({
    projectId: { value: projectId },
    teamId: { value: teamId },
    handoffId: 'handoff-1',
    expectedRevision: 9007199254740993n,
    action: 'pause',
    reason: 'Check the release',
  });
  expect(first.requestId).toMatch(/^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/);
  expect(second.requestId).toBe(first.requestId);
});

it('requires a cancellation reason before confirming cancel', async () => {
  const request = vi
    .fn<typeof fetch>()
    .mockResolvedValueOnce(activityReply())
    .mockResolvedValueOnce(controlReply(entry({ status: 'cancelled', revision: 9007199254740995n })))
    .mockResolvedValueOnce(activityReply({ entries: [] }));
  vi.stubGlobal('fetch', request);
  render(page());
  await screen.findByText('handoff-1');
  fireEvent.click(screen.getByRole('button', { name: 'Cancel' }));
  const dialog = within(await screen.findByRole('dialog'));
  expect(dialog.getByRole('button', { name: 'Confirm cancel' })).toBeDisabled();
  fireEvent.change(dialog.getByLabelText('Reason'), { target: { value: 'Operator stop' } });
  fireEvent.click(dialog.getByRole('button', { name: 'Confirm cancel' }));
  await waitFor(() => expect(request.mock.calls.some(([path]) => path === controlRoute)).toBe(true));
  const body = fromBinary(
    teamCollaboration.ControlHandoffRequestSchema,
    request.mock.calls.find(([path]) => path === controlRoute)![1]!.body as Uint8Array,
  );
  expect(body).toMatchObject({ action: 'cancel', reason: 'Operator stop', handoffId: 'handoff-1' });
});

it.each([
  [403, 'permission_denied', 'do not have access'],
  [401, 'unauthenticated', 'session'],
  [409, 'aborted', 'session'],
] as const)('protects against stale session or access on %s', async (status, code, expected) => {
  const signedOut = vi.fn();
  const denial = Response.json(
    { code, message: 'internal details' },
    { status, headers: status === 409 ? { 'TrogonAI-Session': 'mismatch' } : {} },
  );
  vi.stubGlobal('fetch', vi.fn<typeof fetch>().mockResolvedValueOnce(denial));
  render(page(signedOut));
  if (status === 401 || status === 409) {
    await waitFor(() => expect(signedOut).toHaveBeenCalledOnce());
    expect(screen.queryByRole('list')).toBeNull();
  } else {
    expect(await screen.findByRole('alert')).toHaveTextContent(expected);
    expect(screen.queryByText(/internal details/)).toBeNull();
  }
});

it.each([
  { entries: [entry({ handoffId: '' })] },
  { entries: [entry({ senderAgentId: '' })] },
  { entries: [entry(), entry()] },
  { entries: [entry({ revision: 0n })] },
])('rejects an invalid activity response %o', async (invalid) => {
  vi.stubGlobal('fetch', vi.fn<typeof fetch>().mockResolvedValueOnce(activityReply(invalid)));
  render(page());
  expect(await screen.findByRole('alert')).toHaveTextContent('could not be verified');
  expect(screen.queryByRole('list')).toBeNull();
});

it('refreshes activity independently of the roster form', async () => {
  const request = vi
    .fn<typeof fetch>()
    .mockResolvedValueOnce(activityReply())
    .mockResolvedValueOnce(activityReply({ entries: [] }));
  vi.stubGlobal('fetch', request);
  render(page());
  await screen.findByText('handoff-1');
  fireEvent.click(screen.getByRole('button', { name: 'Refresh activity' }));
  expect(await screen.findByText('No handoff activity for this team.')).toBeVisible();
  expect(request).toHaveBeenCalledTimes(2);
  expect(request.mock.calls.every(([path]) => path === activityRoute)).toBe(true);
});

it('removes activity while a refresh rechecks access', async () => {
  let respond!: (response: Response) => void;
  const pending = new Promise<Response>((resolve) => {
    respond = resolve;
  });
  const request = vi.fn<typeof fetch>().mockResolvedValueOnce(activityReply()).mockReturnValueOnce(pending);
  vi.stubGlobal('fetch', request);
  render(page());
  await screen.findByText('handoff-1');
  fireEvent.click(screen.getByRole('button', { name: 'Refresh activity' }));
  await screen.findByText('Loading handoff activity…');
  expect(screen.queryByText('handoff-1')).toBeNull();
  expect(screen.queryByRole('button', { name: 'Cancel' })).toBeNull();
  respond(Response.json({ code: 'permission_denied' }, { status: 403 }));
  expect(await screen.findByRole('alert')).toHaveTextContent('do not have access');
});

it('clears activity and ends the session immediately on a rejected operator credential', async () => {
  const signedOut = vi.fn();
  const request = vi
    .fn<typeof fetch>()
    .mockResolvedValueOnce(activityReply())
    .mockResolvedValueOnce(new Response(null, { status: 401 }));
  vi.stubGlobal('fetch', request);
  render(page(signedOut));
  fireEvent.click(await screen.findByRole('button', { name: 'Pause' }));
  const dialog = within(await screen.findByRole('dialog'));
  fireEvent.change(dialog.getByLabelText('Reason'), { target: { value: 'Review before running' } });
  fireEvent.click(dialog.getByRole('button', { name: 'Confirm pause' }));
  await waitFor(() => expect(signedOut).toHaveBeenCalledOnce());
  expect(screen.queryByText('handoff-1')).toBeNull();
  expect(request).toHaveBeenCalledTimes(2);
});
