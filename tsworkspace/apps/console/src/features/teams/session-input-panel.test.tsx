import { Code, ConnectError } from '@connectrpc/connect';
import { onlineManager, QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';

import type { HandoffEntry } from './activity-client';
import type { SessionInputClient, SessionInputView } from './session-input-client';
import { sessionInputQuestion } from './session-input-display';
import { eligibleSessionInputHandoffs, SessionInputPanel } from './session-input-panel';

const projectId = 'shop.eu';
const teamId = 'checkout.*';
const expiresAtMs = 4_102_444_800_000n;
const pollMs = 5_000;

async function advancePoll() {
  await act(() => vi.advanceTimersByTimeAsync(pollMs));
}

function entry(overrides: Partial<HandoffEntry> = {}): HandoffEntry {
  return {
    handoffId: 'handoff-1',
    senderAgentId: 'agent:lead',
    recipientAgentId: 'agent:remy',
    status: 'prepared',
    replyTo: '',
    revision: 1n,
    timestampMs: 1n,
    reservedTurns: 1,
    turnLimit: 3,
    ...overrides,
  };
}

function input(overrides: Partial<SessionInputView> = {}): SessionInputView {
  return {
    requestId: 'req-1',
    handoffId: 'handoff-1',
    revision: 3n,
    expiresAtMs,
    state: 'pending',
    ...overrides,
  };
}

function mockClient(partial: Partial<SessionInputClient> = {}): SessionInputClient {
  return {
    getSessionInput: vi.fn(async (request) =>
      input({
        handoffId: request.handoffId,
        requestId: request.handoffId === 'handoff-2' ? 'req-2' : 'req-1',
      }),
    ),
    answerSessionInput: vi.fn(async (request) => {
      if (request.decision === 'decline') {
        return input({
          requestId: request.requestId,
          handoffId: request.handoffId,
          revision: request.expectedRevision + 1n,
          state: 'declined',
        });
      }
      return input({
        requestId: request.requestId,
        handoffId: request.handoffId,
        revision: request.expectedRevision + 1n,
        state: 'answered',
        choice: request.decision,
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
  entries = [entry(), entry({ handoffId: 'handoff-2', senderAgentId: 'agent:sage', status: 'turns_exhausted' })],
  onUnauthenticated = vi.fn(),
}: {
  client?: SessionInputClient;
  project?: string;
  team?: string;
  tag?: string;
  entries?: readonly HandoffEntry[];
  onUnauthenticated?: () => void;
} = {}) {
  return (
    <QueryClientProvider client={new QueryClient()}>
      <SessionInputPanel
        project={project}
        teamId={team}
        tag={tag}
        entries={entries}
        onUnauthenticated={onUnauthenticated}
        client={client}
      />
    </QueryClientProvider>
  );
}

async function loadHandoff(client: SessionInputClient = mockClient(), handoffId = 'handoff-1') {
  render(page({ client }));
  fireEvent.change(screen.getByLabelText('Eligible handoff'), { target: { value: handoffId } });
  fireEvent.click(screen.getByRole('button', { name: 'Load review choice' }));
  await screen.findByText(sessionInputQuestion);
  return client;
}

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.restoreAllMocks();
  onlineManager.setOnline(true);
});

it('lists only prepared and turns_exhausted direct originals with a reserved turn', () => {
  expect(
    eligibleSessionInputHandoffs([
      entry({ handoffId: 'keep-prepared', status: 'prepared' }),
      entry({ handoffId: 'keep-exhausted', status: 'turns_exhausted' }),
      entry({ handoffId: 'skip-accepted', status: 'accepted' }),
      entry({ handoffId: 'skip-awaiting', status: 'awaiting_review' }),
      entry({ handoffId: 'skip-queued', status: 'queued' }),
      entry({
        handoffId: 'skip-reply',
        replyTo: 'msg-other',
        senderAgentId: 'agent:remy',
        recipientAgentId: 'agent:lead',
      }),
      entry({
        handoffId: 'skip-role',
        requestedWork: { roleId: 'reviewer', budget: 3n, requiredCapabilities: [] },
      }),
      entry({ handoffId: 'skip-zero-turns', reservedTurns: 0 }),
      entry({ handoffId: 'skip-missing-turns', reservedTurns: undefined, turnLimit: undefined }),
    ]).map((item) => item.handoffId),
  ).toEqual(['keep-prepared', 'keep-exhausted']);
});

it('excludes originals that already show a committed reply on this page', () => {
  const original = entry({ handoffId: 'msg-original' });
  const open = entry({ handoffId: 'msg-open', senderAgentId: 'agent:sage', recipientAgentId: 'agent:remy' });
  const reply = entry({
    handoffId: 'msg-reply',
    status: 'queued',
    replyTo: 'msg-original',
    senderAgentId: 'agent:remy',
    recipientAgentId: 'agent:lead',
    reservedTurns: 0,
  });
  const sameDirection = entry({
    handoffId: 'msg-same-direction',
    status: 'queued',
    replyTo: 'msg-original',
    senderAgentId: 'agent:lead',
    recipientAgentId: 'agent:remy',
    reservedTurns: 0,
  });
  expect(eligibleSessionInputHandoffs([original, open, reply, sameDirection]).map((item) => item.handoffId)).toEqual([
    'msg-open',
  ]);
});

it('lists only eligible handoffs and loads a request on demand', async () => {
  const client = mockClient();
  render(
    page({
      client,
      entries: [
        entry(),
        entry({ handoffId: 'handoff-2', status: 'turns_exhausted' }),
        entry({ handoffId: 'skip-me', status: 'accepted' }),
        entry({
          handoffId: 'skip-role',
          requestedWork: { roleId: 'reviewer', budget: 2n, requiredCapabilities: [] },
        }),
        entry({
          handoffId: 'skip-reply',
          replyTo: 'msg-other',
          senderAgentId: 'agent:remy',
          recipientAgentId: 'agent:lead',
        }),
        entry({ handoffId: 'skip-zero', reservedTurns: 0 }),
      ],
    }),
  );
  expect(client.getSessionInput).not.toHaveBeenCalled();
  expect(screen.getByRole('option', { name: /handoff-1/ })).toBeInTheDocument();
  expect(screen.getByRole('option', { name: /handoff-2/ })).toBeInTheDocument();
  expect(screen.queryByRole('option', { name: /skip-me/ })).toBeNull();
  expect(screen.queryByRole('option', { name: /skip-role/ })).toBeNull();
  expect(screen.queryByRole('option', { name: /skip-reply/ })).toBeNull();
  expect(screen.queryByRole('option', { name: /skip-zero/ })).toBeNull();
  fireEvent.change(screen.getByLabelText('Eligible handoff'), { target: { value: 'handoff-1' } });
  expect(client.getSessionInput).not.toHaveBeenCalled();
  fireEvent.click(screen.getByRole('button', { name: 'Load review choice' }));
  const current = within(await screen.findByRole('region', { name: 'Current review choice' }));
  expect(await current.findByText(sessionInputQuestion)).toBeVisible();
  expect(current.getByText('req-1')).toBeVisible();
  expect(client.getSessionInput).toHaveBeenCalledWith(
    expect.objectContaining({ projectId, teamId, handoffId: 'handoff-1' }),
  );
});

it('hides a prepared original once a committed reply appears on the page', async () => {
  const client = mockClient();
  const view = render(page({ client, entries: [entry()] }));
  expect(screen.getByRole('option', { name: /handoff-1/ })).toBeInTheDocument();
  view.rerender(
    page({
      client,
      entries: [
        entry(),
        entry({
          handoffId: 'reply-1',
          status: 'queued',
          replyTo: 'handoff-1',
          senderAgentId: 'agent:remy',
          recipientAgentId: 'agent:lead',
          reservedTurns: 0,
        }),
      ],
    }),
  );
  expect(screen.queryByLabelText('Eligible handoff')).toBeNull();
  expect(screen.getByRole('status')).toHaveTextContent('No prepared or exhausted handoffs on this page');
});

it('answers with a closed decision and the loaded revision', async () => {
  const client = mockClient({
    getSessionInput: vi
      .fn()
      .mockResolvedValueOnce(input())
      .mockResolvedValueOnce(input({ revision: 4n, state: 'answered', choice: 'security' })),
  });
  await loadHandoff(client);
  fireEvent.click(screen.getByRole('button', { name: 'Security' }));
  await waitFor(() => expect(client.answerSessionInput).toHaveBeenCalledTimes(1));
  expect(client.answerSessionInput).toHaveBeenCalledWith(
    expect.objectContaining({
      projectId,
      teamId,
      handoffId: 'handoff-1',
      requestId: 'req-1',
      expectedRevision: 3n,
      decision: 'security',
    }),
  );
  expect(await screen.findByText('Answered with Security.')).toBeVisible();
  expect(screen.queryByRole('button', { name: 'Security' })).toBeNull();
  expect(client.getSessionInput).toHaveBeenCalledTimes(2);
});

it('offers Decline without free-form text', async () => {
  const client = mockClient({
    getSessionInput: vi
      .fn()
      .mockResolvedValueOnce(input())
      .mockResolvedValueOnce(input({ revision: 4n, state: 'declined' })),
  });
  await loadHandoff(client);
  expect(screen.queryByRole('textbox')).toBeNull();
  fireEvent.click(screen.getByRole('button', { name: 'Decline' }));
  await waitFor(() => expect(client.answerSessionInput).toHaveBeenCalledTimes(1));
  expect(client.answerSessionInput).toHaveBeenCalledWith(expect.objectContaining({ decision: 'decline' }));
  expect(await screen.findByText(/declined and cannot be answered/i)).toBeVisible();
});

it('prevents duplicate submits while an answer is in flight', async () => {
  let finish!: (value: SessionInputView) => void;
  const pendingAnswer = new Promise<SessionInputView>((resolve) => {
    finish = resolve;
  });
  const client = mockClient({
    getSessionInput: vi
      .fn()
      .mockResolvedValueOnce(input())
      .mockResolvedValueOnce(input({ revision: 4n, state: 'answered', choice: 'correctness' })),
    answerSessionInput: vi.fn(() => pendingAnswer),
  });
  await loadHandoff(client);
  const correctness = await screen.findByRole('button', { name: 'Correctness' });
  await waitFor(() => expect(correctness).toBeEnabled());
  fireEvent.click(correctness);
  await waitFor(() => expect(client.answerSessionInput).toHaveBeenCalledTimes(1));
  expect(screen.getByRole('button', { name: 'Correctness' })).toBeDisabled();
  expect(screen.getByRole('button', { name: 'Security' })).toBeDisabled();
  fireEvent.click(screen.getByRole('button', { name: 'Performance' }));
  expect(client.answerSessionInput).toHaveBeenCalledTimes(1);
  finish(
    input({
      revision: 4n,
      state: 'answered',
      choice: 'correctness',
    }),
  );
  expect(await screen.findByText('Answered with Correctness.')).toBeVisible();
});

it('explains a missing request without inventing placeholder data', async () => {
  const client = mockClient({
    getSessionInput: vi.fn(async () => {
      throw new ConnectError('missing', Code.NotFound);
    }),
  });
  render(page({ client }));
  fireEvent.change(screen.getByLabelText('Eligible handoff'), { target: { value: 'handoff-1' } });
  fireEvent.click(screen.getByRole('button', { name: 'Load review choice' }));
  expect(await screen.findByRole('alert')).toHaveTextContent('No review choice request found');
  expect(screen.queryByText('req-1')).toBeNull();
  expect(screen.queryByText(sessionInputQuestion)).toBeNull();
});

it('explains unavailable requests', async () => {
  const client = mockClient({
    getSessionInput: vi.fn(async () => {
      throw new ConnectError('down', Code.Unavailable);
    }),
  });
  render(page({ client }));
  fireEvent.change(screen.getByLabelText('Eligible handoff'), { target: { value: 'handoff-1' } });
  fireEvent.click(screen.getByRole('button', { name: 'Load review choice' }));
  expect(await screen.findByRole('alert')).toHaveTextContent('Review choice is unavailable');
});

it('explains an already answered request without offering decisions', async () => {
  const client = mockClient({
    getSessionInput: vi.fn(async () => input({ state: 'answered', choice: 'performance' })),
  });
  render(page({ client }));
  fireEvent.change(screen.getByLabelText('Eligible handoff'), { target: { value: 'handoff-1' } });
  fireEvent.click(screen.getByRole('button', { name: 'Load review choice' }));
  expect(await screen.findByText('Answered with Performance.')).toBeVisible();
  expect(screen.queryByRole('button', { name: 'Correctness' })).toBeNull();
});

it('keeps the handoff picker after PermissionDenied so another handoff can load', async () => {
  const signedOut = vi.fn();
  const client = mockClient({
    getSessionInput: vi.fn(async (request) => {
      if (request.handoffId === 'handoff-1') throw new ConnectError('denied', Code.PermissionDenied);
      return input({ handoffId: 'handoff-2', requestId: 'req-2' });
    }),
  });
  render(page({ client, onUnauthenticated: signedOut }));
  fireEvent.change(screen.getByLabelText('Eligible handoff'), { target: { value: 'handoff-1' } });
  fireEvent.click(screen.getByRole('button', { name: 'Load review choice' }));
  expect(await screen.findByRole('alert')).toHaveTextContent('do not have access');
  expect(signedOut).not.toHaveBeenCalled();
  expect(screen.getByLabelText('Eligible handoff')).toBeEnabled();
  fireEvent.change(screen.getByLabelText('Eligible handoff'), { target: { value: 'handoff-2' } });
  expect(screen.queryByRole('region', { name: 'Current review choice' })).toBeNull();
  fireEvent.click(screen.getByRole('button', { name: 'Load review choice' }));
  expect(await screen.findByText('req-2')).toBeVisible();
  expect(await screen.findByText(sessionInputQuestion)).toBeVisible();
  expect(signedOut).not.toHaveBeenCalled();
});

it('requires a fresh read after changing away and back', async () => {
  const client = mockClient();
  render(page({ client }));
  fireEvent.change(screen.getByLabelText('Eligible handoff'), { target: { value: 'handoff-1' } });
  fireEvent.click(screen.getByRole('button', { name: 'Load review choice' }));
  expect(await screen.findByText('req-1')).toBeVisible();
  expect(client.getSessionInput).toHaveBeenCalledTimes(1);
  fireEvent.change(screen.getByLabelText('Eligible handoff'), { target: { value: 'handoff-2' } });
  expect(screen.queryByText('req-1')).toBeNull();
  expect(screen.queryByRole('region', { name: 'Current review choice' })).toBeNull();
  fireEvent.change(screen.getByLabelText('Eligible handoff'), { target: { value: 'handoff-1' } });
  expect(screen.queryByText('req-1')).toBeNull();
  expect(screen.queryByText(sessionInputQuestion)).toBeNull();
  fireEvent.click(screen.getByRole('button', { name: 'Load review choice' }));
  expect(await screen.findByText(sessionInputQuestion)).toBeVisible();
  expect(client.getSessionInput).toHaveBeenCalledTimes(2);
  expect(client.getSessionInput).toHaveBeenLastCalledWith(expect.objectContaining({ handoffId: 'handoff-1' }));
});

it('drops cached request data when the signed context changes', async () => {
  const client = mockClient();
  const view = render(page({ client, tag: 'session-a' }));
  fireEvent.change(screen.getByLabelText('Eligible handoff'), { target: { value: 'handoff-1' } });
  fireEvent.click(screen.getByRole('button', { name: 'Load review choice' }));
  expect(await screen.findByText('req-1')).toBeVisible();
  view.rerender(page({ client, tag: 'session-b' }));
  expect(screen.queryByText('req-1')).toBeNull();
  expect(screen.queryByRole('region', { name: 'Current review choice' })).toBeNull();
  expect(screen.getByLabelText('Eligible handoff')).toHaveValue('');
  fireEvent.change(screen.getByLabelText('Eligible handoff'), { target: { value: 'handoff-1' } });
  fireEvent.click(screen.getByRole('button', { name: 'Load review choice' }));
  expect(await screen.findByText(sessionInputQuestion)).toBeVisible();
  expect(client.getSessionInput).toHaveBeenCalledTimes(2);
});

it('does not leak a loaded review choice across project or team changes', async () => {
  let release!: (value: SessionInputView) => void;
  const pending = new Promise<SessionInputView>((resolve) => {
    release = resolve;
  });
  const client = mockClient({
    getSessionInput: vi.fn(async (request) => {
      if (request.projectId === 'project-a' || request.teamId === 'team-a') return pending;
      return input({
        requestId: 'req-b',
        handoffId: request.handoffId,
        revision: 5n,
      });
    }),
  });
  const queries = new QueryClient();
  const view = render(
    <QueryClientProvider client={queries}>
      <SessionInputPanel
        project="project-a"
        teamId="team-a"
        tag="current"
        entries={[entry()]}
        onUnauthenticated={vi.fn()}
        client={client}
      />
    </QueryClientProvider>,
  );
  fireEvent.change(screen.getByLabelText('Eligible handoff'), { target: { value: 'handoff-1' } });
  fireEvent.click(screen.getByRole('button', { name: 'Load review choice' }));
  expect(await screen.findByText('Loading review choice…')).toBeVisible();
  view.rerender(
    <QueryClientProvider client={queries}>
      <SessionInputPanel
        project="project-b"
        teamId="team-b"
        tag="current"
        entries={[entry()]}
        onUnauthenticated={vi.fn()}
        client={client}
      />
    </QueryClientProvider>,
  );
  expect(screen.queryByText('Loading review choice…')).toBeNull();
  expect(screen.getByLabelText('Eligible handoff')).toHaveValue('');
  fireEvent.change(screen.getByLabelText('Eligible handoff'), { target: { value: 'handoff-1' } });
  fireEvent.click(screen.getByRole('button', { name: 'Load review choice' }));
  expect(await screen.findByText('req-b')).toBeVisible();
  expect(screen.getByText(sessionInputQuestion)).toBeVisible();
  await act(async () => {
    release(input({ requestId: 'req-a-stale', handoffId: 'handoff-1' }));
  });
  expect(screen.queryByText('req-a-stale')).toBeNull();
  expect(screen.getByText('req-b')).toBeVisible();
});

it('answers the replacement request id after a stale pending request conflicts', async () => {
  const client = mockClient({
    getSessionInput: vi
      .fn()
      .mockResolvedValueOnce(input({ requestId: 'req-old', revision: 3n }))
      .mockResolvedValueOnce(input({ requestId: 'req-new', revision: 1n }))
      .mockResolvedValueOnce(input({ requestId: 'req-new', revision: 2n, state: 'answered', choice: 'security' })),
    answerSessionInput: vi
      .fn()
      .mockRejectedValueOnce(new ConnectError('conflict', Code.Aborted))
      .mockResolvedValueOnce(input({ requestId: 'req-new', revision: 2n, state: 'answered', choice: 'security' })),
  });
  await loadHandoff(client);
  expect(screen.getByText('req-old')).toBeVisible();
  fireEvent.click(screen.getByRole('button', { name: 'Security' }));
  expect(await screen.findByRole('alert')).toHaveTextContent('review choice changed');
  expect(client.answerSessionInput).toHaveBeenCalledWith(
    expect.objectContaining({ requestId: 'req-old', expectedRevision: 3n, decision: 'security' }),
  );
  fireEvent.click(screen.getByRole('button', { name: 'Refresh request' }));
  expect(await screen.findByText('req-new')).toBeVisible();
  expect(screen.getByText(sessionInputQuestion)).toBeVisible();
  fireEvent.click(screen.getByRole('button', { name: 'Security' }));
  await waitFor(() => expect(client.answerSessionInput).toHaveBeenCalledTimes(2));
  expect(client.answerSessionInput).toHaveBeenLastCalledWith(
    expect.objectContaining({
      projectId,
      teamId,
      handoffId: 'handoff-1',
      requestId: 'req-new',
      expectedRevision: 1n,
      decision: 'security',
    }),
  );
  expect(await screen.findByText('Answered with Security.')).toBeVisible();
});

it('hides stale request data during a mutation race until a fresh read finishes', async () => {
  let finishAnswer!: (value: SessionInputView) => void;
  let finishRefresh!: (value: SessionInputView) => void;
  const client = mockClient({
    getSessionInput: vi
      .fn()
      .mockResolvedValueOnce(input())
      .mockImplementationOnce(
        () =>
          new Promise<SessionInputView>((resolve) => {
            finishRefresh = resolve;
          }),
      ),
    answerSessionInput: vi.fn(
      () =>
        new Promise<SessionInputView>((resolve) => {
          finishAnswer = resolve;
        }),
    ),
  });
  await loadHandoff(client);
  fireEvent.click(screen.getByRole('button', { name: 'Correctness' }));
  await waitFor(() => expect(client.answerSessionInput).toHaveBeenCalledTimes(1));
  finishAnswer(input({ revision: 4n, state: 'answered', choice: 'correctness' }));
  expect(await screen.findByText('Loading review choice…')).toBeVisible();
  expect(screen.queryByText('req-1')).toBeNull();
  expect(screen.queryByText(sessionInputQuestion)).toBeNull();
  finishRefresh(input({ revision: 4n, state: 'answered', choice: 'correctness' }));
  expect(await screen.findByText('Answered with Correctness.')).toBeVisible();
});

it('clears a stale loaded request when the handoff leaves the eligible list', async () => {
  const client = mockClient();
  const view = render(page({ client }));
  fireEvent.change(screen.getByLabelText('Eligible handoff'), { target: { value: 'handoff-1' } });
  fireEvent.click(screen.getByRole('button', { name: 'Load review choice' }));
  await screen.findByRole('region', { name: 'Current review choice' });
  view.rerender(page({ client, entries: [entry({ handoffId: 'handoff-2', status: 'turns_exhausted' })] }));
  expect(screen.queryByRole('region', { name: 'Current review choice' })).toBeNull();
  expect(screen.getByLabelText('Eligible handoff')).toHaveValue('');
  expect(screen.getByRole('button', { name: 'Load review choice' })).toBeDisabled();
});

it('reloads on conflict before another answer', async () => {
  const client = mockClient({
    getSessionInput: vi
      .fn()
      .mockResolvedValueOnce(input())
      .mockResolvedValueOnce(input({ revision: 9n })),
    answerSessionInput: vi.fn(async () => {
      throw new ConnectError('conflict', Code.Aborted);
    }),
  });
  await loadHandoff(client);
  fireEvent.click(screen.getByRole('button', { name: 'Performance' }));
  expect(await screen.findByRole('alert')).toHaveTextContent('review choice changed');
  fireEvent.click(screen.getByRole('button', { name: 'Refresh request' }));
  expect(await screen.findByText(sessionInputQuestion)).toBeVisible();
  expect(screen.getByText('9')).toBeVisible();
});

it('fails closed and signs out only when unauthenticated', async () => {
  const signedOut = vi.fn();
  const client = mockClient({
    getSessionInput: vi.fn(async () => {
      throw new ConnectError('gone', Code.Unauthenticated);
    }),
  });
  render(page({ client, onUnauthenticated: signedOut }));
  fireEvent.change(screen.getByLabelText('Eligible handoff'), { target: { value: 'handoff-1' } });
  fireEvent.click(screen.getByRole('button', { name: 'Load review choice' }));
  await waitFor(() => expect(signedOut).toHaveBeenCalledOnce());
  expect(screen.queryByRole('region', { name: 'Current review choice' })).toBeNull();
  expect(screen.queryByLabelText('Eligible handoff')).toBeNull();
});

it('explains when no eligible handoffs are listed', () => {
  render(page({ entries: [entry({ status: 'accepted' })] }));
  expect(screen.getByRole('status')).toHaveTextContent('No prepared or exhausted handoffs on this page');
  expect(screen.queryByLabelText('Eligible handoff')).toBeNull();
});

it('polls a loaded pending review while visible and keeps decision focus across unchanged reads', async () => {
  vi.useFakeTimers({ toFake: ['setInterval', 'clearInterval'] });
  const visibility = vi.spyOn(document, 'visibilityState', 'get').mockReturnValue('visible');
  const client = mockClient();
  await loadHandoff(client);
  const security = screen.getByRole('button', { name: 'Security' });
  security.focus();
  expect(security).toHaveFocus();
  await advancePoll();
  expect(client.getSessionInput).toHaveBeenCalledTimes(2);
  expect(screen.getByText(sessionInputQuestion)).toBeVisible();
  expect(screen.queryByText('Loading review choice…')).toBeNull();
  expect(screen.getByRole('button', { name: 'Security' })).toBeEnabled();
  expect(screen.getByRole('button', { name: 'Security' })).toHaveFocus();

  const callsWhileVisible = vi.mocked(client.getSessionInput).mock.calls.length;
  visibility.mockReturnValue('hidden');
  fireEvent(document, new Event('visibilitychange'));
  await advancePoll();
  expect(client.getSessionInput).toHaveBeenCalledTimes(callsWhileVisible);
});

it('reflects a second operator answer without clearing an unchanged pending view first', async () => {
  vi.useFakeTimers({ toFake: ['setInterval', 'clearInterval'] });
  vi.spyOn(document, 'visibilityState', 'get').mockReturnValue('visible');
  const client = mockClient({
    getSessionInput: vi
      .fn()
      .mockResolvedValueOnce(input())
      .mockResolvedValueOnce(input({ revision: 4n, state: 'answered', choice: 'security' })),
  });
  await loadHandoff(client);
  expect(screen.getByRole('button', { name: 'Security' })).toBeEnabled();
  await advancePoll();
  expect(await screen.findByText('Answered with Security.')).toBeVisible();
  expect(screen.queryByText('Loading review choice…')).toBeNull();
  expect(screen.queryByRole('button', { name: 'Security' })).toBeNull();
  expect(screen.queryByRole('button', { name: 'Correctness' })).toBeNull();
  const callsAfterAnswer = vi.mocked(client.getSessionInput).mock.calls.length;
  await advancePoll();
  expect(client.getSessionInput).toHaveBeenCalledTimes(callsAfterAnswer);
});

it('removes withdrawn decisions and stops revalidation', async () => {
  vi.useFakeTimers({ toFake: ['setInterval', 'clearInterval'] });
  vi.spyOn(document, 'visibilityState', 'get').mockReturnValue('visible');
  const client = mockClient({
    getSessionInput: vi
      .fn()
      .mockResolvedValueOnce(input())
      .mockResolvedValueOnce(input({ revision: 4n, state: 'withdrawn' })),
  });
  await loadHandoff(client);
  await advancePoll();
  expect(await screen.findByText(/withdrawn and cannot be answered/i)).toBeVisible();
  expect(screen.queryByRole('button', { name: 'Security' })).toBeNull();
  expect(screen.queryByText(sessionInputQuestion)).toBeNull();
  const callsAfterWithdrawn = vi.mocked(client.getSessionInput).mock.calls.length;
  await advancePoll();
  expect(client.getSessionInput).toHaveBeenCalledTimes(callsAfterWithdrawn);
});

it('removes decisions when a later poll loses access and stops revalidation', async () => {
  vi.useFakeTimers({ toFake: ['setInterval', 'clearInterval'] });
  vi.spyOn(document, 'visibilityState', 'get').mockReturnValue('visible');
  const signedOut = vi.fn();
  const client = mockClient({
    getSessionInput: vi
      .fn()
      .mockResolvedValueOnce(input())
      .mockRejectedValueOnce(new ConnectError('denied', Code.PermissionDenied)),
  });
  render(page({ client, onUnauthenticated: signedOut }));
  fireEvent.change(screen.getByLabelText('Eligible handoff'), { target: { value: 'handoff-1' } });
  fireEvent.click(screen.getByRole('button', { name: 'Load review choice' }));
  expect(await screen.findByText(sessionInputQuestion)).toBeVisible();
  await advancePoll();
  expect(await screen.findByRole('alert')).toHaveTextContent('do not have access');
  expect(screen.queryByText(sessionInputQuestion)).toBeNull();
  expect(screen.queryByRole('button', { name: 'Security' })).toBeNull();
  expect(signedOut).not.toHaveBeenCalled();
  const callsAfterDenied = vi.mocked(client.getSessionInput).mock.calls.length;
  await advancePoll();
  expect(client.getSessionInput).toHaveBeenCalledTimes(callsAfterDenied);
});

it('does not revalidate while an answer is in flight', async () => {
  vi.useFakeTimers({ toFake: ['setInterval', 'clearInterval'] });
  vi.spyOn(document, 'visibilityState', 'get').mockReturnValue('visible');
  let finish!: (value: SessionInputView) => void;
  const pendingAnswer = new Promise<SessionInputView>((resolve) => {
    finish = resolve;
  });
  const client = mockClient({
    getSessionInput: vi
      .fn()
      .mockResolvedValueOnce(input())
      .mockReturnValueOnce(pendingAnswer)
      .mockResolvedValueOnce(input({ revision: 4n, state: 'answered', choice: 'correctness' })),
    answerSessionInput: vi.fn(() => pendingAnswer),
  });
  await loadHandoff(client);
  await advancePoll();
  const poll = vi.mocked(client.getSessionInput).mock.calls[1][0];
  expect(poll.signal?.aborted).toBe(false);
  fireEvent.click(screen.getByRole('button', { name: 'Correctness' }));
  await waitFor(() => expect(client.answerSessionInput).toHaveBeenCalledTimes(1));
  await advancePoll();
  expect(poll.signal?.aborted).toBe(true);
  const back = screen.getByRole('button', { name: 'Back to pending reviews' });
  expect(back).toBeDisabled();
  fireEvent.click(back);
  expect(screen.getByRole('region', { name: 'Current review choice' })).toBeVisible();
  expect(client.getSessionInput).toHaveBeenCalledTimes(2);
  expect(client.answerSessionInput).toHaveBeenCalledWith(
    expect.objectContaining({ requestId: 'req-1', expectedRevision: 3n, decision: 'correctness' }),
  );
  finish(input({ revision: 4n, state: 'answered', choice: 'correctness' }));
  expect(await screen.findByText('Answered with Correctness.')).toBeVisible();
});

it('fails an offline answer click without calling the signed endpoint', async () => {
  onlineManager.setOnline(false);
  const client = mockClient();
  await loadHandoff(client);
  fireEvent.click(screen.getByRole('button', { name: 'Security' }));
  expect(await screen.findByRole('alert')).toHaveTextContent('Review choice is unavailable');
  expect(client.answerSessionInput).not.toHaveBeenCalled();
});

it('does not replay an offline answer after leaving the review and reconnecting', async () => {
  onlineManager.setOnline(false);
  const client = mockClient();
  render(page({ client }));
  fireEvent.change(screen.getByLabelText('Eligible handoff'), { target: { value: 'handoff-1' } });
  fireEvent.click(screen.getByRole('button', { name: 'Load review choice' }));
  expect(await screen.findByText(sessionInputQuestion)).toBeVisible();
  fireEvent.click(screen.getByRole('button', { name: 'Security' }));
  expect(await screen.findByRole('alert')).toHaveTextContent('Review choice is unavailable');
  fireEvent.change(screen.getByLabelText('Eligible handoff'), { target: { value: 'handoff-2' } });
  expect(screen.queryByRole('region', { name: 'Current review choice' })).toBeNull();
  onlineManager.setOnline(true);
  await act(async () => {});
  expect(client.answerSessionInput).not.toHaveBeenCalled();
});

it('refuses to submit when the request already expired before a delayed timer fires', async () => {
  const now = 1_700_000_000_000;
  let current = now;
  vi.spyOn(Date, 'now').mockImplementation(() => current);
  const client = mockClient({
    getSessionInput: vi.fn(async () => input({ expiresAtMs: BigInt(now + 5_000) })),
  });
  await loadHandoff(client);
  expect(screen.getByRole('button', { name: 'Security' })).toBeEnabled();
  current = now + 10_000;
  fireEvent.click(screen.getByRole('button', { name: 'Security' }));
  expect(client.answerSessionInput).not.toHaveBeenCalled();
  expect(await screen.findByText(/expired/i)).toBeVisible();
  expect(screen.queryByRole('button', { name: 'Security' })).toBeNull();
  expect(client.answerSessionInput).not.toHaveBeenCalled();
});

it('requires a fresh click after an offline answer failure once back online', async () => {
  onlineManager.setOnline(false);
  const client = mockClient({
    getSessionInput: vi
      .fn()
      .mockResolvedValueOnce(input())
      .mockResolvedValueOnce(input())
      .mockResolvedValueOnce(input({ revision: 4n, state: 'answered', choice: 'security' })),
  });
  await loadHandoff(client);
  fireEvent.click(screen.getByRole('button', { name: 'Security' }));
  expect(await screen.findByRole('alert')).toHaveTextContent('Review choice is unavailable');
  expect(client.answerSessionInput).not.toHaveBeenCalled();

  onlineManager.setOnline(true);
  await act(async () => {});
  expect(client.answerSessionInput).not.toHaveBeenCalled();

  fireEvent.click(screen.getByRole('button', { name: 'Refresh request' }));
  expect(await screen.findByText(sessionInputQuestion)).toBeVisible();
  fireEvent.click(screen.getByRole('button', { name: 'Security' }));
  await waitFor(() => expect(client.answerSessionInput).toHaveBeenCalledTimes(1));
  expect(client.answerSessionInput).toHaveBeenCalledWith(
    expect.objectContaining({
      projectId,
      teamId,
      handoffId: 'handoff-1',
      requestId: 'req-1',
      expectedRevision: 3n,
      decision: 'security',
    }),
  );
  expect(await screen.findByText('Answered with Security.')).toBeVisible();
});

it('recovers a lost decision response with an authoritative read and never retries the answer', async () => {
  const client = mockClient({
    getSessionInput: vi
      .fn()
      .mockResolvedValueOnce(input())
      .mockResolvedValueOnce(input({ revision: 4n, state: 'answered', choice: 'security' })),
    answerSessionInput: vi.fn(async () => {
      throw new ConnectError('timeout', Code.DeadlineExceeded);
    }),
  });
  await loadHandoff(client);
  fireEvent.click(screen.getByRole('button', { name: 'Security' }));
  await waitFor(() => expect(client.answerSessionInput).toHaveBeenCalledTimes(1));
  expect(await screen.findByText('Answered with Security.')).toBeVisible();
  expect(screen.queryByRole('button', { name: 'Security' })).toBeNull();
  expect(screen.queryByText(sessionInputQuestion)).toBeNull();
  expect(screen.queryByRole('alert')).toBeNull();
  expect(client.answerSessionInput).toHaveBeenCalledTimes(1);
  expect(client.getSessionInput).toHaveBeenCalledTimes(2);
});

it('keeps a still-pending request after an uncertain answer and requires a fresh click', async () => {
  const client = mockClient({
    getSessionInput: vi
      .fn()
      .mockResolvedValueOnce(input())
      .mockResolvedValueOnce(input())
      .mockResolvedValueOnce(input({ revision: 4n, state: 'answered', choice: 'correctness' })),
    answerSessionInput: vi
      .fn()
      .mockRejectedValueOnce(new ConnectError('lost', Code.Unknown))
      .mockResolvedValueOnce(input({ revision: 4n, state: 'answered', choice: 'correctness' })),
  });
  await loadHandoff(client);
  fireEvent.click(screen.getByRole('button', { name: 'Correctness' }));
  await waitFor(() => expect(client.answerSessionInput).toHaveBeenCalledTimes(1));
  expect(await screen.findByText(sessionInputQuestion)).toBeVisible();
  expect(await screen.findByRole('alert')).toHaveTextContent('This request is still pending');
  expect(screen.getByRole('button', { name: 'Correctness' })).toBeEnabled();
  expect(client.answerSessionInput).toHaveBeenCalledTimes(1);
  expect(client.getSessionInput).toHaveBeenCalledTimes(2);

  fireEvent.click(screen.getByRole('button', { name: 'Correctness' }));
  await waitFor(() => expect(client.answerSessionInput).toHaveBeenCalledTimes(2));
  expect(await screen.findByText('Answered with Correctness.')).toBeVisible();
  expect(screen.queryByRole('alert')).toBeNull();
});

it('drops decisions when access is lost during recovery after a delivered answer', async () => {
  const signedOut = vi.fn();
  const client = mockClient({
    getSessionInput: vi
      .fn()
      .mockResolvedValueOnce(input())
      .mockRejectedValueOnce(new ConnectError('denied', Code.PermissionDenied)),
    answerSessionInput: vi.fn(async () => {
      throw new ConnectError('cut off', Code.Unavailable);
    }),
  });
  render(page({ client, onUnauthenticated: signedOut }));
  fireEvent.change(screen.getByLabelText('Eligible handoff'), { target: { value: 'handoff-1' } });
  fireEvent.click(screen.getByRole('button', { name: 'Load review choice' }));
  expect(await screen.findByText(sessionInputQuestion)).toBeVisible();
  fireEvent.click(screen.getByRole('button', { name: 'Security' }));
  await waitFor(() => expect(client.answerSessionInput).toHaveBeenCalledTimes(1));
  await waitFor(() => expect(screen.getByRole('alert')).toHaveTextContent('do not have access'));
  expect(screen.queryByText(sessionInputQuestion)).toBeNull();
  expect(screen.queryByRole('button', { name: 'Security' })).toBeNull();
  expect(screen.queryByText('Answered with')).toBeNull();
  expect(screen.queryByText(/confirm delivery/i)).toBeNull();
  expect(signedOut).not.toHaveBeenCalled();
  expect(client.answerSessionInput).toHaveBeenCalledTimes(1);
  expect(client.getSessionInput).toHaveBeenCalledTimes(2);
});

it('hides decision controls when access is revoked on the authoritative read after a successful answer', async () => {
  const signedOut = vi.fn();
  const client = mockClient({
    getSessionInput: vi
      .fn()
      .mockResolvedValueOnce(input())
      .mockRejectedValueOnce(new ConnectError('denied', Code.PermissionDenied)),
    answerSessionInput: vi.fn(async () => input({ revision: 4n, state: 'answered', choice: 'performance' })),
  });
  render(page({ client, onUnauthenticated: signedOut }));
  fireEvent.change(screen.getByLabelText('Eligible handoff'), { target: { value: 'handoff-1' } });
  fireEvent.click(screen.getByRole('button', { name: 'Load review choice' }));
  expect(await screen.findByText(sessionInputQuestion)).toBeVisible();
  fireEvent.click(screen.getByRole('button', { name: 'Performance' }));
  await waitFor(() => expect(client.answerSessionInput).toHaveBeenCalledTimes(1));
  expect(await screen.findByRole('alert')).toHaveTextContent('do not have access');
  expect(screen.queryByText('Answered with Performance.')).toBeNull();
  expect(screen.queryByRole('button', { name: 'Performance' })).toBeNull();
  expect(signedOut).not.toHaveBeenCalled();
  expect(client.getSessionInput).toHaveBeenCalledTimes(2);
});

it('keeps the delivery warning scoped to the submitted request', async () => {
  const client = mockClient({
    getSessionInput: vi
      .fn()
      .mockResolvedValueOnce(input())
      .mockResolvedValueOnce(input({ requestId: 'replacement' })),
    answerSessionInput: vi.fn().mockRejectedValueOnce(new ConnectError('invalid response', Code.DataLoss)),
  });
  await loadHandoff(client);
  fireEvent.click(screen.getByRole('button', { name: 'Security' }));
  expect(await screen.findByText('replacement')).toBeVisible();
  expect(screen.queryByRole('alert')).toBeNull();
  expect(client.answerSessionInput).toHaveBeenCalledTimes(1);
  expect(client.getSessionInput).toHaveBeenCalledTimes(2);
});

function eligiblePageEntries(count: number): HandoffEntry[] {
  return Array.from({ length: count }, (_, index) =>
    entry({
      handoffId: `scan-${index + 1}`,
      senderAgentId: `agent:s${index}`,
      recipientAgentId: `agent:r${index}`,
    }),
  );
}

it('offers Find pending reviews while the reader is unloaded and does not query until clicked', async () => {
  const client = mockClient();
  render(page({ client }));
  expect(screen.getByRole('button', { name: 'Find pending reviews' })).toBeEnabled();
  expect(client.getSessionInput).not.toHaveBeenCalled();
  fireEvent.change(screen.getByLabelText('Eligible handoff'), { target: { value: 'handoff-1' } });
  fireEvent.click(screen.getByRole('button', { name: 'Load review choice' }));
  await screen.findByRole('region', { name: 'Current review choice' });
  expect(screen.queryByRole('button', { name: 'Find pending reviews' })).toBeNull();
});

it('lists only pending unexpired matches from a mixed scan and opens a fresh reader without answering', async () => {
  const now = 1_700_000_000_000;
  vi.spyOn(Date, 'now').mockReturnValue(now);
  const signedOut = vi.fn();
  const client = mockClient({
    getSessionInput: vi.fn(async (request) => {
      switch (request.handoffId) {
        case 'keep-pending':
          return input({ handoffId: 'keep-pending', requestId: 'req-keep' });
        case 'also-pending':
          return input({ handoffId: 'also-pending', requestId: 'req-also' });
        case 'already-answered':
          return input({ handoffId: 'already-answered', state: 'answered', choice: 'security' });
        case 'already-expired':
          return input({ handoffId: 'already-expired', expiresAtMs: BigInt(now - 1) });
        case 'missing':
          throw new ConnectError('missing', Code.NotFound);
        case 'denied':
          throw new ConnectError('denied', Code.PermissionDenied);
        default:
          throw new ConnectError('missing', Code.NotFound);
      }
    }),
  });
  const entries = [
    entry({ handoffId: 'keep-pending' }),
    entry({ handoffId: 'missing', senderAgentId: 'agent:a', recipientAgentId: 'agent:b' }),
    entry({ handoffId: 'denied', senderAgentId: 'agent:c', recipientAgentId: 'agent:d' }),
    entry({ handoffId: 'already-answered', senderAgentId: 'agent:e', recipientAgentId: 'agent:f' }),
    entry({ handoffId: 'already-expired', senderAgentId: 'agent:g', recipientAgentId: 'agent:h' }),
    entry({ handoffId: 'also-pending', senderAgentId: 'agent:i', recipientAgentId: 'agent:j' }),
  ];
  render(page({ client, entries, onUnauthenticated: signedOut }));
  fireEvent.click(screen.getByRole('button', { name: 'Find pending reviews' }));
  const keep = await screen.findByRole('button', { name: 'Open review for keep-pending' });
  const also = screen.getByRole('button', { name: 'Open review for also-pending' });
  expect(keep).toBeVisible();
  expect(also).toBeVisible();
  expect(keep).toHaveAccessibleDescription(/agent:lead → agent:remy/);
  expect(also).toHaveAccessibleDescription(/agent:i → agent:j/);
  expect(screen.queryByRole('button', { name: 'Open review for missing' })).toBeNull();
  expect(screen.queryByRole('button', { name: 'Open review for denied' })).toBeNull();
  expect(screen.queryByRole('button', { name: 'Open review for already-answered' })).toBeNull();
  expect(screen.queryByRole('button', { name: 'Open review for already-expired' })).toBeNull();
  expect(screen.queryByRole('region', { name: 'Current review choice' })).toBeNull();
  expect(screen.queryByText(sessionInputQuestion)).toBeNull();
  expect(screen.queryByText('req-keep')).toBeNull();
  expect(screen.queryByText('req-also')).toBeNull();
  expect(client.answerSessionInput).not.toHaveBeenCalled();
  expect(signedOut).not.toHaveBeenCalled();
  expect(client.getSessionInput).toHaveBeenCalledTimes(6);

  fireEvent.click(also);
  const current = within(await screen.findByRole('region', { name: 'Current review choice' }));
  expect(await current.findByText(sessionInputQuestion)).toBeVisible();
  expect(current.getByText('req-also')).toBeVisible();
  expect(screen.getByRole('button', { name: 'Back to pending reviews' })).toBeEnabled();
  expect(screen.queryByRole('button', { name: 'Find pending reviews' })).toBeNull();
  expect(client.getSessionInput).toHaveBeenCalledTimes(7);
  expect(client.getSessionInput).toHaveBeenLastCalledWith(
    expect.objectContaining({ projectId, teamId, handoffId: 'also-pending' }),
  );
  expect(client.answerSessionInput).not.toHaveBeenCalled();
});

it('returns to pending reviews without changing the handoff or starting a new read or decision', async () => {
  const client = mockClient();
  render(page({ client, entries: [entry()] }));
  fireEvent.click(screen.getByRole('button', { name: 'Find pending reviews' }));
  fireEvent.click(await screen.findByRole('button', { name: 'Open review for handoff-1' }));
  expect(await screen.findByText(sessionInputQuestion)).toBeVisible();
  expect(client.getSessionInput).toHaveBeenCalledTimes(2);
  expect(screen.getByLabelText('Eligible handoff')).toHaveValue('handoff-1');

  fireEvent.click(screen.getByRole('button', { name: 'Back to pending reviews' }));
  expect(screen.queryByRole('region', { name: 'Current review choice' })).toBeNull();
  expect(screen.queryByText(sessionInputQuestion)).toBeNull();
  expect(screen.queryByText('req-1')).toBeNull();
  expect(screen.queryByRole('button', { name: /Open review for/ })).toBeNull();
  expect(screen.getByLabelText('Eligible handoff')).toHaveValue('handoff-1');
  expect(screen.getByRole('button', { name: 'Find pending reviews' })).toBeEnabled();
  expect(screen.getByRole('button', { name: 'Load review choice' })).toBeEnabled();
  expect(client.getSessionInput).toHaveBeenCalledTimes(2);
  expect(client.answerSessionInput).not.toHaveBeenCalled();
});

it('updates participant labels and clears matches when the eligible page changes', async () => {
  const client = mockClient();
  const view = render(page({ client, entries: [entry()] }));
  fireEvent.click(screen.getByRole('button', { name: 'Find pending reviews' }));
  const open = await screen.findByRole('button', { name: 'Open review for handoff-1' });
  expect(open).toHaveAccessibleDescription(/agent:lead → agent:remy/);
  view.rerender(page({ client, entries: [entry({ senderAgentId: 'agent:quinn', recipientAgentId: 'agent:sage' })] }));
  expect(open).toHaveAccessibleDescription(/agent:quinn → agent:sage/);
  view.rerender(page({ client, entries: [entry({ handoffId: 'handoff-2' })] }));
  expect(screen.queryByRole('button', { name: /Open review for/ })).toBeNull();
  expect(client.getSessionInput).toHaveBeenCalledTimes(1);
});

it('cancels a pending read on Back and ignores its late reply after reopening the same handoff', async () => {
  let release!: (view: SessionInputView) => void;
  const delayed = new Promise<SessionInputView>((resolve) => {
    release = resolve;
  });
  const client = mockClient({
    getSessionInput: vi
      .fn()
      .mockReturnValueOnce(delayed)
      .mockResolvedValueOnce(input({ requestId: 'current-id' })),
  });
  render(page({ client, entries: [entry()] }));
  fireEvent.change(screen.getByLabelText('Eligible handoff'), { target: { value: 'handoff-1' } });
  fireEvent.click(screen.getByRole('button', { name: 'Load review choice' }));
  const { signal } = vi.mocked(client.getSessionInput).mock.calls[0][0];
  expect(signal?.aborted).toBe(false);
  fireEvent.click(screen.getByRole('button', { name: 'Back to pending reviews' }));
  expect(signal?.aborted).toBe(true);
  fireEvent.click(screen.getByRole('button', { name: 'Load review choice' }));
  expect(await screen.findByText('current-id')).toBeVisible();
  await act(async () => release(input({ requestId: 'old-id' })));
  expect(screen.getByText('current-id')).toBeVisible();
  expect(screen.queryByText('old-id')).toBeNull();
  expect(client.getSessionInput).toHaveBeenCalledTimes(2);
  expect(client.answerSessionInput).not.toHaveBeenCalled();
});

it('freshly loads an opened match and can lose access without signing out', async () => {
  const signedOut = vi.fn();
  const client = mockClient({
    getSessionInput: vi
      .fn()
      .mockResolvedValueOnce(input({ handoffId: 'handoff-1', requestId: 'req-scan' }))
      .mockRejectedValueOnce(new ConnectError('denied', Code.PermissionDenied)),
  });
  render(page({ client, entries: [entry()], onUnauthenticated: signedOut }));
  fireEvent.click(screen.getByRole('button', { name: 'Find pending reviews' }));
  fireEvent.click(await screen.findByRole('button', { name: 'Open review for handoff-1' }));
  expect(await screen.findByRole('alert')).toHaveTextContent('do not have access');
  expect(screen.queryByText(sessionInputQuestion)).toBeNull();
  expect(screen.queryByText('req-scan')).toBeNull();
  expect(signedOut).not.toHaveBeenCalled();
  expect(client.answerSessionInput).not.toHaveBeenCalled();
  expect(client.getSessionInput).toHaveBeenCalledTimes(2);
});

it.each(['page', 'selection', 'cancel'])('discards late review results after a %s change', async (change) => {
  let release!: (value: SessionInputView) => void;
  const pending = new Promise<SessionInputView>((resolve) => {
    release = resolve;
  });
  const client = mockClient({ getSessionInput: vi.fn(() => pending) });
  const view = render(page({ client }));
  fireEvent.click(screen.getByRole('button', { name: 'Find pending reviews' }));
  const started = vi.mocked(client.getSessionInput).mock.calls;
  expect(started).toHaveLength(2);
  if (change === 'page') {
    view.rerender(page({ client, entries: eligiblePageEntries(2) }));
  } else if (change === 'selection') {
    fireEvent.change(screen.getByLabelText('Eligible handoff'), { target: { value: 'handoff-2' } });
  } else {
    fireEvent.click(screen.getByRole('button', { name: 'Cancel search' }));
  }
  expect(started.every(([request]) => request.signal?.aborted)).toBe(true);
  await act(async () => release(input()));
  expect(screen.queryByRole('button', { name: /Open review for/ })).toBeNull();
  expect(screen.getByRole('button', { name: 'Find pending reviews' })).toBeEnabled();
});

it('shows a match before other reads finish and removes it at its exclusive deadline', async () => {
  vi.useFakeTimers();
  let fail!: (error: ConnectError) => void;
  const pending = new Promise<SessionInputView>((_, reject) => {
    fail = reject;
  });
  const deadline = BigInt(Date.now() + 1000);
  const client = mockClient({
    getSessionInput: vi.fn(async ({ handoffId }) =>
      handoffId === 'handoff-1' ? input({ expiresAtMs: deadline }) : pending,
    ),
  });
  render(page({ client }));
  await act(async () => {
    fireEvent.click(screen.getByRole('button', { name: 'Find pending reviews' }));
  });
  expect(screen.getByRole('button', { name: 'Open review for handoff-1' })).toBeEnabled();
  await act(() => vi.advanceTimersByTimeAsync(1000));
  expect(screen.queryByRole('button', { name: /Open review for/ })).toBeNull();
  await act(async () => fail(new ConnectError('private diagnostic', Code.Unavailable)));
  expect(screen.getByText(/Could not check every handoff/)).toBeVisible();
  expect(screen.queryByText(/private diagnostic/)).toBeNull();
  expect(client.answerSessionInput).not.toHaveBeenCalled();
});

it('signs out once when Find hits Unauthenticated', async () => {
  const signedOut = vi.fn();
  const client = mockClient({
    getSessionInput: vi.fn(async () => {
      throw new ConnectError('gone', Code.Unauthenticated);
    }),
  });
  render(
    page({
      client,
      entries: eligiblePageEntries(5),
      onUnauthenticated: signedOut,
    }),
  );
  fireEvent.click(screen.getByRole('button', { name: 'Find pending reviews' }));
  await waitFor(() => expect(signedOut).toHaveBeenCalledOnce());
  expect(screen.queryByRole('button', { name: 'Find pending reviews' })).toBeNull();
  expect(screen.queryByLabelText('Eligible handoff')).toBeNull();
  expect(screen.queryByRole('button', { name: /Open review for/ })).toBeNull();
});

it('keeps at most three concurrent GetSessionInput calls during Find', async () => {
  let inflight = 0;
  let peak = 0;
  const releases: Array<() => void> = [];
  const client = mockClient({
    getSessionInput: vi.fn(
      (request) =>
        new Promise<SessionInputView>((resolve) => {
          inflight += 1;
          peak = Math.max(peak, inflight);
          releases.push(() => {
            inflight -= 1;
            resolve(input({ handoffId: request.handoffId, requestId: `req-${request.handoffId}` }));
          });
        }),
    ),
  });
  render(page({ client, entries: eligiblePageEntries(8) }));
  fireEvent.click(screen.getByRole('button', { name: 'Find pending reviews' }));
  await waitFor(() => expect(releases.length).toBe(3));
  expect(peak).toBe(3);
  expect(client.getSessionInput).toHaveBeenCalledTimes(3);

  await act(async () => {
    releases.splice(0).forEach((done) => done());
  });
  await waitFor(() => expect(releases.length).toBe(3));
  expect(peak).toBe(3);

  await act(async () => {
    releases.splice(0).forEach((done) => done());
  });
  await waitFor(() => expect(releases.length).toBe(2));
  await act(async () => {
    releases.splice(0).forEach((done) => done());
  });
  await waitFor(() => expect(client.getSessionInput).toHaveBeenCalledTimes(8));
  expect(peak).toBe(3);
  expect(await screen.findByRole('button', { name: 'Open review for scan-1' })).toBeVisible();
});

it('checks at most one hundred eligible handoffs per Find click', async () => {
  const client = mockClient({
    getSessionInput: vi.fn(async (request) => input({ handoffId: request.handoffId })),
  });
  render(page({ client, entries: eligiblePageEntries(105) }));
  fireEvent.click(screen.getByRole('button', { name: 'Find pending reviews' }));
  await waitFor(() => expect(client.getSessionInput).toHaveBeenCalledTimes(100));
  expect(client.getSessionInput).toHaveBeenCalledTimes(100);
  expect(screen.queryByRole('button', { name: 'Open review for scan-101' })).toBeNull();
  expect(await screen.findByRole('button', { name: 'Open review for scan-1' })).toBeVisible();
  expect(await screen.findByRole('button', { name: 'Open review for scan-100' })).toBeVisible();
});

it('orders pending reviews by deadline then ID and opens only freshly loaded choices', async () => {
  vi.useFakeTimers();
  const start = Date.now();
  const early = BigInt(start + 2_500);
  const late = BigInt(start + 5_000);
  const release = new Map<string, (view: SessionInputView) => void>();
  const client = mockClient({
    getSessionInput: vi.fn(({ handoffId }) => {
      if (release.has(handoffId)) {
        return Promise.resolve(input({ handoffId, requestId: 'req-late-open', expiresAtMs: late }));
      }
      return new Promise<SessionInputView>((resolve) => {
        release.set(handoffId, resolve);
      });
    }),
  });
  render(page({ client, entries: ['late', 'zeta', 'alpha'].map((handoffId) => entry({ handoffId })) }));
  fireEvent.click(screen.getByRole('button', { name: 'Find pending reviews' }));
  expect(release.size).toBe(3);
  await act(async () => {
    release.get('late')?.(input({ handoffId: 'late', expiresAtMs: late }));
  });
  const lateButton = screen.getByRole('button', { name: 'Open review for late' });
  const description = lateButton.getAttribute('aria-describedby');
  expect(lateButton).toBeVisible();
  expect(screen.getByText('5 s remaining')).toBeVisible();

  await act(async () => {
    release.get('zeta')?.(input({ handoffId: 'zeta', expiresAtMs: early }));
    release.get('alpha')?.(input({ handoffId: 'alpha', expiresAtMs: early }));
  });
  const opens = () => screen.getAllByRole('button', { name: /^Open review for / });
  expect(opens().map((button) => button.textContent)).toEqual([
    'Open review for alpha',
    'Open review for zeta',
    'Open review for late',
  ]);
  expect(opens()[0]).toHaveAccessibleDescription(/3 s remaining/);
  expect(opens()[2]).toHaveAccessibleDescription(/5 s remaining/);
  expect(opens()[2].getAttribute('aria-describedby')).toBe(description);
  expect(screen.getAllByText('3 s remaining')).toHaveLength(2);
  await act(() => vi.advanceTimersByTimeAsync(1_000));
  expect(screen.getAllByText('2 s remaining')).toHaveLength(2);
  expect(screen.getByText('4 s remaining')).toBeVisible();

  await act(() => vi.advanceTimersByTimeAsync(1_500));
  expect(opens()).toHaveLength(1);
  expect(opens()[0]).toHaveAccessibleDescription(/3 s remaining/);
  expect(screen.getByText('3 s remaining')).toBeVisible();
  expect(client.getSessionInput).toHaveBeenCalledTimes(3);
  fireEvent.click(screen.getByRole('button', { name: 'Open review for late' }));
  await act(() => vi.advanceTimersByTimeAsync(1));
  const current = within(screen.getByRole('region', { name: 'Current review choice' }));
  expect(current.getByText('req-late-open')).toBeVisible();
  expect(current.getByRole('timer')).toHaveTextContent('3 s remaining');
  expect(client.getSessionInput).toHaveBeenCalledTimes(4);
  await act(() => vi.advanceTimersByTimeAsync(2_499));
  expect(current.queryByRole('timer')).toBeNull();
  expect(current.queryByRole('button', { name: 'Security' })).toBeNull();
  expect(client.answerSessionInput).not.toHaveBeenCalled();
});
