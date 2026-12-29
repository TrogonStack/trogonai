import { Code, ConnectError } from '@connectrpc/connect';
import { onlineManager, QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';

import type { SessionToolPermissionClient, SessionToolPermissionView } from './session-tool-permission-client';
import { sessionToolPermissionQuestion } from './session-tool-permission-display';
import { SessionToolPermissionPanel } from './session-tool-permission-panel';

const projectId = 'shop.eu';
const teamId = 'checkout.*';
const expiresAtMs = 4_102_444_800_000n;
const pollMs = 5_000;
const operationDigest = Uint8Array.from({ length: 32 }, (_, index) => index + 1);
const argumentsDigest = Uint8Array.from({ length: 32 }, (_, index) => 100 - index);

async function advancePoll() {
  await act(() => vi.advanceTimersByTimeAsync(pollMs));
}

function permission(overrides: Partial<SessionToolPermissionView> = {}): SessionToolPermissionView {
  return {
    requestId: 'req-1',
    handoffId: 'handoff-1',
    operationId: 'op-1',
    revision: 3n,
    expiresAtMs,
    state: 'pending',
    operationName: 'Bash',
    operationSha256: operationDigest,
    argumentsSha256: argumentsDigest,
    ...overrides,
  };
}

function mockClient(partial: Partial<SessionToolPermissionClient> = {}): SessionToolPermissionClient {
  return {
    getSessionToolPermission: vi.fn(async (request) =>
      permission({
        handoffId: request.handoffId,
        operationId: request.operationId,
        requestId: request.operationId === 'op-2' ? 'req-2' : 'req-1',
      }),
    ),
    decideSessionToolPermission: vi.fn(async (request) => {
      if (request.decision === 'deny') {
        return permission({
          requestId: request.requestId,
          handoffId: request.handoffId,
          operationId: request.operationId,
          revision: request.expectedRevision + 1n,
          state: 'denied',
          decision: 'deny',
        });
      }
      return permission({
        requestId: request.requestId,
        handoffId: request.handoffId,
        operationId: request.operationId,
        revision: request.expectedRevision + 1n,
        state: 'approved',
        decision: 'approve_once',
      });
    }),
    ...partial,
  };
}

function page({
  client = mockClient(),
  project = projectId,
  team = teamId,
  tag = 'current',
  onUnauthenticated = vi.fn(),
}: {
  client?: SessionToolPermissionClient;
  project?: string;
  team?: string;
  tag?: string;
  onUnauthenticated?: () => void;
} = {}) {
  return (
    <QueryClientProvider client={new QueryClient()}>
      <SessionToolPermissionPanel
        project={project}
        teamId={team}
        tag={tag}
        onUnauthenticated={onUnauthenticated}
        client={client}
      />
    </QueryClientProvider>
  );
}

async function loadRequest(
  client: SessionToolPermissionClient = mockClient(),
  handoffId = 'handoff-1',
  operationId = 'op-1',
) {
  render(page({ client }));
  fireEvent.change(screen.getByLabelText('Handoff ID'), { target: { value: handoffId } });
  fireEvent.change(screen.getByLabelText('Operation ID'), { target: { value: operationId } });
  fireEvent.click(screen.getByRole('button', { name: 'Load tool permission' }));
  await screen.findByText(sessionToolPermissionQuestion);
  return client;
}

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.restoreAllMocks();
  onlineManager.setOnline(true);
});

it('loads only after exact handoff and operation IDs are entered', async () => {
  const client = mockClient();
  render(page({ client }));
  expect(client.getSessionToolPermission).not.toHaveBeenCalled();
  expect(screen.getByRole('button', { name: 'Load tool permission' })).toBeDisabled();
  fireEvent.change(screen.getByLabelText('Handoff ID'), { target: { value: 'handoff-1' } });
  expect(screen.getByRole('button', { name: 'Load tool permission' })).toBeDisabled();
  fireEvent.change(screen.getByLabelText('Operation ID'), { target: { value: 'op-1' } });
  fireEvent.click(screen.getByRole('button', { name: 'Load tool permission' }));
  const current = within(await screen.findByRole('region', { name: 'Current tool permission' }));
  expect(await current.findByText(sessionToolPermissionQuestion)).toBeVisible();
  expect(current.getByText('req-1')).toBeVisible();
  expect(current.getByText('Bash')).toBeVisible();
  expect(current.getByText(/010203040506/)).toBeVisible();
  expect(client.getSessionToolPermission).toHaveBeenCalledWith(
    expect.objectContaining({ projectId, teamId, handoffId: 'handoff-1', operationId: 'op-1' }),
  );
});

it('decides with approve once and the loaded revision', async () => {
  const client = mockClient({
    getSessionToolPermission: vi
      .fn()
      .mockResolvedValueOnce(permission())
      .mockResolvedValueOnce(permission({ revision: 4n, state: 'approved', decision: 'approve_once' })),
  });
  await loadRequest(client);
  fireEvent.click(screen.getByRole('button', { name: 'Approve once' }));
  await waitFor(() => expect(client.decideSessionToolPermission).toHaveBeenCalledTimes(1));
  expect(client.decideSessionToolPermission).toHaveBeenCalledWith(
    expect.objectContaining({
      projectId,
      teamId,
      handoffId: 'handoff-1',
      operationId: 'op-1',
      requestId: 'req-1',
      expectedRevision: 3n,
      decision: 'approve_once',
    }),
  );
  expect(await screen.findByText(/Approved once\. Host consumption is still required/)).toBeVisible();
  expect(screen.queryByRole('button', { name: 'Approve once' })).toBeNull();
  expect(client.getSessionToolPermission).toHaveBeenCalledTimes(2);
});

it('offers Deny without free-form text or automatic approval', async () => {
  const client = mockClient({
    getSessionToolPermission: vi
      .fn()
      .mockResolvedValueOnce(permission())
      .mockResolvedValueOnce(permission({ revision: 4n, state: 'denied', decision: 'deny' })),
  });
  await loadRequest(client);
  expect(screen.queryByRole('textbox', { name: /reason|decision/i })).toBeNull();
  expect(client.decideSessionToolPermission).not.toHaveBeenCalled();
  fireEvent.click(screen.getByRole('button', { name: 'Deny' }));
  await waitFor(() => expect(client.decideSessionToolPermission).toHaveBeenCalledTimes(1));
  expect(client.decideSessionToolPermission).toHaveBeenCalledWith(expect.objectContaining({ decision: 'deny' }));
  expect(await screen.findByText(/Denied\. No tool grant was issued/)).toBeVisible();
});

it('prevents duplicate submits while a decision is in flight', async () => {
  let finish!: (value: SessionToolPermissionView) => void;
  const pendingDecide = new Promise<SessionToolPermissionView>((resolve) => {
    finish = resolve;
  });
  const client = mockClient({
    getSessionToolPermission: vi
      .fn()
      .mockResolvedValueOnce(permission())
      .mockResolvedValueOnce(permission({ revision: 4n, state: 'approved', decision: 'approve_once' })),
    decideSessionToolPermission: vi.fn(() => pendingDecide),
  });
  await loadRequest(client);
  const approve = await screen.findByRole('button', { name: 'Approve once' });
  await waitFor(() => expect(approve).toBeEnabled());
  fireEvent.click(approve);
  await waitFor(() => expect(client.decideSessionToolPermission).toHaveBeenCalledTimes(1));
  expect(screen.getByRole('button', { name: 'Approve once' })).toBeDisabled();
  expect(screen.getByRole('button', { name: 'Deny' })).toBeDisabled();
  fireEvent.click(screen.getByRole('button', { name: 'Deny' }));
  expect(client.decideSessionToolPermission).toHaveBeenCalledTimes(1);
  finish(permission({ revision: 4n, state: 'approved', decision: 'approve_once' }));
  expect(await screen.findByText(/Approved once\. Host consumption is still required/)).toBeVisible();
});

it('explains a missing request without inventing placeholder data', async () => {
  const client = mockClient({
    getSessionToolPermission: vi.fn(async () => {
      throw new ConnectError('missing', Code.NotFound);
    }),
  });
  render(page({ client }));
  fireEvent.change(screen.getByLabelText('Handoff ID'), { target: { value: 'handoff-1' } });
  fireEvent.change(screen.getByLabelText('Operation ID'), { target: { value: 'op-1' } });
  fireEvent.click(screen.getByRole('button', { name: 'Load tool permission' }));
  expect(await screen.findByRole('alert')).toHaveTextContent('No tool permission request found');
  expect(screen.queryByText('req-1')).toBeNull();
  expect(screen.queryByText(sessionToolPermissionQuestion)).toBeNull();
});

it('requires a fresh read after changing away and back', async () => {
  const client = mockClient();
  render(page({ client }));
  fireEvent.change(screen.getByLabelText('Handoff ID'), { target: { value: 'handoff-1' } });
  fireEvent.change(screen.getByLabelText('Operation ID'), { target: { value: 'op-1' } });
  fireEvent.click(screen.getByRole('button', { name: 'Load tool permission' }));
  expect(await screen.findByText('req-1')).toBeVisible();
  expect(client.getSessionToolPermission).toHaveBeenCalledTimes(1);
  fireEvent.change(screen.getByLabelText('Operation ID'), { target: { value: 'op-2' } });
  expect(screen.queryByText('req-1')).toBeNull();
  expect(screen.queryByRole('region', { name: 'Current tool permission' })).toBeNull();
  fireEvent.change(screen.getByLabelText('Operation ID'), { target: { value: 'op-1' } });
  expect(screen.queryByText('req-1')).toBeNull();
  expect(screen.queryByText(sessionToolPermissionQuestion)).toBeNull();
  fireEvent.click(screen.getByRole('button', { name: 'Load tool permission' }));
  expect(await screen.findByText(sessionToolPermissionQuestion)).toBeVisible();
  expect(client.getSessionToolPermission).toHaveBeenCalledTimes(2);
  expect(client.getSessionToolPermission).toHaveBeenLastCalledWith(
    expect.objectContaining({ handoffId: 'handoff-1', operationId: 'op-1' }),
  );
});

it('does not leak a loaded request across project or team changes', async () => {
  let release!: (value: SessionToolPermissionView) => void;
  const pending = new Promise<SessionToolPermissionView>((resolve) => {
    release = resolve;
  });
  const client = mockClient({
    getSessionToolPermission: vi.fn(async (request) => {
      if (request.projectId === 'project-a' || request.teamId === 'team-a') return pending;
      return permission({
        requestId: 'req-b',
        handoffId: request.handoffId,
        operationId: request.operationId,
        revision: 5n,
      });
    }),
  });
  const queries = new QueryClient();
  const view = render(
    <QueryClientProvider client={queries}>
      <SessionToolPermissionPanel
        project="project-a"
        teamId="team-a"
        tag="current"
        onUnauthenticated={vi.fn()}
        client={client}
      />
    </QueryClientProvider>,
  );
  fireEvent.change(screen.getByLabelText('Handoff ID'), { target: { value: 'handoff-1' } });
  fireEvent.change(screen.getByLabelText('Operation ID'), { target: { value: 'op-1' } });
  fireEvent.click(screen.getByRole('button', { name: 'Load tool permission' }));
  expect(await screen.findByText('Loading tool permission…')).toBeVisible();
  view.rerender(
    <QueryClientProvider client={queries}>
      <SessionToolPermissionPanel
        project="project-b"
        teamId="team-b"
        tag="current"
        onUnauthenticated={vi.fn()}
        client={client}
      />
    </QueryClientProvider>,
  );
  expect(screen.queryByText('Loading tool permission…')).toBeNull();
  expect(screen.getByLabelText('Handoff ID')).toHaveValue('');
  expect(screen.getByLabelText('Operation ID')).toHaveValue('');
  fireEvent.change(screen.getByLabelText('Handoff ID'), { target: { value: 'handoff-1' } });
  fireEvent.change(screen.getByLabelText('Operation ID'), { target: { value: 'op-1' } });
  fireEvent.click(screen.getByRole('button', { name: 'Load tool permission' }));
  expect(await screen.findByText('req-b')).toBeVisible();
  expect(screen.getByText(sessionToolPermissionQuestion)).toBeVisible();
  await act(async () => {
    release(permission({ requestId: 'req-a-stale', handoffId: 'handoff-1', operationId: 'op-1' }));
  });
  expect(screen.queryByText('req-a-stale')).toBeNull();
  expect(screen.getByText('req-b')).toBeVisible();
});

it('requires a fresh read when a decision reply is lost after the host accepted it', async () => {
  const client = mockClient({
    getSessionToolPermission: vi
      .fn()
      .mockResolvedValueOnce(permission({ revision: 1n }))
      .mockResolvedValueOnce(permission({ revision: 2n, state: 'approved', decision: 'approve_once' })),
    decideSessionToolPermission: vi.fn().mockRejectedValue(new ConnectError('lost reply', Code.Unavailable)),
  });
  await loadRequest(client);
  fireEvent.click(screen.getByRole('button', { name: 'Approve once' }));
  expect(await screen.findByRole('alert')).toHaveTextContent('The host may have recorded your decision');
  expect(screen.queryByRole('button', { name: 'Deny' })).toBeNull();
  fireEvent.click(screen.getByRole('button', { name: 'Refresh request' }));
  expect(await screen.findByText(/Approved once\. Host consumption is still required/)).toBeVisible();
  expect(client.decideSessionToolPermission).toHaveBeenCalledTimes(1);
});

it('answers the replacement request id after a stale pending request conflicts', async () => {
  const client = mockClient({
    getSessionToolPermission: vi
      .fn()
      .mockResolvedValueOnce(permission({ requestId: 'req-old', revision: 3n }))
      .mockResolvedValueOnce(permission({ requestId: 'req-new', revision: 1n }))
      .mockResolvedValueOnce(
        permission({ requestId: 'req-new', revision: 2n, state: 'approved', decision: 'approve_once' }),
      ),
    decideSessionToolPermission: vi
      .fn()
      .mockRejectedValueOnce(new ConnectError('conflict', Code.Aborted))
      .mockResolvedValueOnce(
        permission({ requestId: 'req-new', revision: 2n, state: 'approved', decision: 'approve_once' }),
      ),
  });
  await loadRequest(client);
  expect(screen.getByText('req-old')).toBeVisible();
  fireEvent.click(screen.getByRole('button', { name: 'Approve once' }));
  expect(await screen.findByRole('alert')).toHaveTextContent('tool permission request changed');
  expect(client.decideSessionToolPermission).toHaveBeenCalledWith(
    expect.objectContaining({ requestId: 'req-old', expectedRevision: 3n, decision: 'approve_once' }),
  );
  fireEvent.click(screen.getByRole('button', { name: 'Refresh request' }));
  expect(await screen.findByText('req-new')).toBeVisible();
  expect(screen.getByText(sessionToolPermissionQuestion)).toBeVisible();
  fireEvent.click(screen.getByRole('button', { name: 'Approve once' }));
  await waitFor(() => expect(client.decideSessionToolPermission).toHaveBeenCalledTimes(2));
  expect(client.decideSessionToolPermission).toHaveBeenLastCalledWith(
    expect.objectContaining({
      projectId,
      teamId,
      handoffId: 'handoff-1',
      operationId: 'op-1',
      requestId: 'req-new',
      expectedRevision: 1n,
      decision: 'approve_once',
    }),
  );
  expect(await screen.findByText(/Approved once\. Host consumption is still required/)).toBeVisible();
});

it('hides stale request data during a mutation race until a fresh read finishes', async () => {
  let finishDecide!: (value: SessionToolPermissionView) => void;
  let finishRefresh!: (value: SessionToolPermissionView) => void;
  const client = mockClient({
    getSessionToolPermission: vi
      .fn()
      .mockResolvedValueOnce(permission())
      .mockImplementationOnce(
        () =>
          new Promise<SessionToolPermissionView>((resolve) => {
            finishRefresh = resolve;
          }),
      ),
    decideSessionToolPermission: vi.fn(
      () =>
        new Promise<SessionToolPermissionView>((resolve) => {
          finishDecide = resolve;
        }),
    ),
  });
  await loadRequest(client);
  fireEvent.click(screen.getByRole('button', { name: 'Approve once' }));
  await waitFor(() => expect(client.decideSessionToolPermission).toHaveBeenCalledTimes(1));
  finishDecide(permission({ revision: 4n, state: 'approved', decision: 'approve_once' }));
  expect(await screen.findByText('Loading tool permission…')).toBeVisible();
  expect(screen.queryByText('req-1')).toBeNull();
  expect(screen.queryByText(sessionToolPermissionQuestion)).toBeNull();
  finishRefresh(permission({ revision: 4n, state: 'approved', decision: 'approve_once' }));
  expect(await screen.findByText(/Approved once\. Host consumption is still required/)).toBeVisible();
});

it('fails closed and signs out only when unauthenticated', async () => {
  const signedOut = vi.fn();
  const client = mockClient({
    getSessionToolPermission: vi.fn(async () => {
      throw new ConnectError('gone', Code.Unauthenticated);
    }),
  });
  render(page({ client, onUnauthenticated: signedOut }));
  fireEvent.change(screen.getByLabelText('Handoff ID'), { target: { value: 'handoff-1' } });
  fireEvent.change(screen.getByLabelText('Operation ID'), { target: { value: 'op-1' } });
  fireEvent.click(screen.getByRole('button', { name: 'Load tool permission' }));
  await waitFor(() => expect(signedOut).toHaveBeenCalledOnce());
  expect(screen.queryByRole('region', { name: 'Current tool permission' })).toBeNull();
  expect(screen.queryByLabelText('Handoff ID')).toBeNull();
});

it('fails an offline decide click without calling the signed endpoint', async () => {
  onlineManager.setOnline(false);
  const client = mockClient();
  await loadRequest(client);
  fireEvent.click(screen.getByRole('button', { name: 'Approve once' }));
  expect(await screen.findByRole('alert')).toHaveTextContent('Tool permission is unavailable');
  expect(client.decideSessionToolPermission).not.toHaveBeenCalled();
});

it('does not replay an offline decision after leaving the request and reconnecting', async () => {
  onlineManager.setOnline(false);
  const client = mockClient();
  render(page({ client }));
  fireEvent.change(screen.getByLabelText('Handoff ID'), { target: { value: 'handoff-1' } });
  fireEvent.change(screen.getByLabelText('Operation ID'), { target: { value: 'op-1' } });
  fireEvent.click(screen.getByRole('button', { name: 'Load tool permission' }));
  expect(await screen.findByText(sessionToolPermissionQuestion)).toBeVisible();
  fireEvent.click(screen.getByRole('button', { name: 'Approve once' }));
  expect(await screen.findByRole('alert')).toHaveTextContent('Tool permission is unavailable');
  fireEvent.change(screen.getByLabelText('Operation ID'), { target: { value: 'op-2' } });
  expect(screen.queryByRole('region', { name: 'Current tool permission' })).toBeNull();
  onlineManager.setOnline(true);
  await act(async () => {});
  expect(client.decideSessionToolPermission).not.toHaveBeenCalled();
});

it('refuses to submit when the request already expired before a delayed timer fires', async () => {
  const now = 1_700_000_000_000;
  let current = now;
  vi.spyOn(Date, 'now').mockImplementation(() => current);
  const client = mockClient({
    getSessionToolPermission: vi.fn(async () => permission({ expiresAtMs: BigInt(now + 5_000) })),
  });
  await loadRequest(client);
  expect(screen.getByRole('button', { name: 'Approve once' })).toBeEnabled();
  current = now + 10_000;
  fireEvent.click(screen.getByRole('button', { name: 'Approve once' }));
  expect(client.decideSessionToolPermission).not.toHaveBeenCalled();
  expect(await screen.findByText(/expired/i)).toBeVisible();
  expect(screen.queryByRole('button', { name: 'Approve once' })).toBeNull();
  expect(client.decideSessionToolPermission).not.toHaveBeenCalled();
});

it('requires a fresh click after an offline decide failure once back online', async () => {
  onlineManager.setOnline(false);
  const client = mockClient({
    getSessionToolPermission: vi
      .fn()
      .mockResolvedValueOnce(permission())
      .mockResolvedValueOnce(permission())
      .mockResolvedValueOnce(permission({ revision: 4n, state: 'approved', decision: 'approve_once' })),
  });
  await loadRequest(client);
  fireEvent.click(screen.getByRole('button', { name: 'Approve once' }));
  expect(await screen.findByRole('alert')).toHaveTextContent('Tool permission is unavailable');
  expect(client.decideSessionToolPermission).not.toHaveBeenCalled();

  onlineManager.setOnline(true);
  await act(async () => {});
  expect(client.decideSessionToolPermission).not.toHaveBeenCalled();

  fireEvent.click(screen.getByRole('button', { name: 'Refresh request' }));
  expect(await screen.findByText(sessionToolPermissionQuestion)).toBeVisible();
  fireEvent.click(screen.getByRole('button', { name: 'Approve once' }));
  await waitFor(() => expect(client.decideSessionToolPermission).toHaveBeenCalledTimes(1));
  expect(client.decideSessionToolPermission).toHaveBeenCalledWith(
    expect.objectContaining({
      projectId,
      teamId,
      handoffId: 'handoff-1',
      operationId: 'op-1',
      requestId: 'req-1',
      expectedRevision: 3n,
      decision: 'approve_once',
    }),
  );
  expect(await screen.findByText(/Approved once\. Host consumption is still required/)).toBeVisible();
});

it('polls a loaded pending request while visible and keeps decision focus across unchanged reads', async () => {
  vi.useFakeTimers({ toFake: ['setInterval', 'clearInterval'] });
  const visibility = vi.spyOn(document, 'visibilityState', 'get').mockReturnValue('visible');
  const client = mockClient();
  await loadRequest(client);
  const approve = screen.getByRole('button', { name: 'Approve once' });
  approve.focus();
  expect(approve).toHaveFocus();
  await advancePoll();
  expect(client.getSessionToolPermission).toHaveBeenCalledTimes(2);
  expect(screen.getByText(sessionToolPermissionQuestion)).toBeVisible();
  expect(screen.queryByText('Loading tool permission…')).toBeNull();
  expect(screen.getByRole('button', { name: 'Approve once' })).toBeEnabled();
  expect(screen.getByRole('button', { name: 'Approve once' })).toHaveFocus();

  const callsWhileVisible = vi.mocked(client.getSessionToolPermission).mock.calls.length;
  visibility.mockReturnValue('hidden');
  fireEvent(document, new Event('visibilitychange'));
  await advancePoll();
  expect(client.getSessionToolPermission).toHaveBeenCalledTimes(callsWhileVisible);
});

it('does not revalidate while a decision is in flight', async () => {
  vi.useFakeTimers({ toFake: ['setInterval', 'clearInterval'] });
  vi.spyOn(document, 'visibilityState', 'get').mockReturnValue('visible');
  let finish!: (value: SessionToolPermissionView) => void;
  const pendingDecide = new Promise<SessionToolPermissionView>((resolve) => {
    finish = resolve;
  });
  const client = mockClient({
    getSessionToolPermission: vi
      .fn()
      .mockResolvedValueOnce(permission())
      .mockReturnValueOnce(pendingDecide)
      .mockResolvedValueOnce(permission({ revision: 4n, state: 'approved', decision: 'approve_once' })),
    decideSessionToolPermission: vi.fn(() => pendingDecide),
  });
  await loadRequest(client);
  await advancePoll();
  const poll = vi.mocked(client.getSessionToolPermission).mock.calls[1][0];
  expect(poll.signal?.aborted).toBe(false);
  fireEvent.click(screen.getByRole('button', { name: 'Approve once' }));
  await waitFor(() => expect(client.decideSessionToolPermission).toHaveBeenCalledTimes(1));
  await advancePoll();
  expect(poll.signal?.aborted).toBe(true);
  expect(client.getSessionToolPermission).toHaveBeenCalledTimes(2);
  expect(client.decideSessionToolPermission).toHaveBeenCalledWith(
    expect.objectContaining({ requestId: 'req-1', expectedRevision: 3n, decision: 'approve_once' }),
  );
  finish(permission({ revision: 4n, state: 'approved', decision: 'approve_once' }));
  expect(await screen.findByText(/Approved once\. Host consumption is still required/)).toBeVisible();
});

it('follows an approval until the executor consumes it and then stops polling', async () => {
  vi.useFakeTimers({ toFake: ['setInterval', 'clearInterval'] });
  vi.spyOn(document, 'visibilityState', 'get').mockReturnValue('visible');
  const client = mockClient({
    getSessionToolPermission: vi
      .fn()
      .mockResolvedValueOnce(permission())
      .mockResolvedValueOnce(permission({ revision: 4n, state: 'approved', decision: 'approve_once' }))
      .mockResolvedValueOnce(permission({ revision: 5n, state: 'consumed' })),
  });
  await loadRequest(client);
  await advancePoll();
  expect(await screen.findByText(/Approved once\. Host consumption/)).toBeVisible();
  expect(screen.queryByRole('button', { name: 'Approve once' })).toBeNull();
  await advancePoll();
  expect(await screen.findByText('Consumed')).toBeVisible();
  await advancePoll();
  expect(client.getSessionToolPermission).toHaveBeenCalledTimes(3);
});
