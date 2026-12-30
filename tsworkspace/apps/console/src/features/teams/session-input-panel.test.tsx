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
  queries = new QueryClient(),
  client = mockClient(),
  project = projectId,
  team = teamId,
  tag = 'current',
  entries = [entry(), entry({ handoffId: 'handoff-2', senderAgentId: 'agent:sage', status: 'turns_exhausted' })],
  onUnauthenticated = vi.fn(),
}: {
  queries?: QueryClient;
  client?: SessionInputClient;
  project?: string;
  team?: string;
  tag?: string;
  entries?: readonly HandoffEntry[];
  onUnauthenticated?: () => void;
} = {}) {
  return (
    <QueryClientProvider client={queries}>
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

it.each([Code.PermissionDenied, Code.NotFound])('clears the pending request on poll error %s', async (code) => {
  vi.useFakeTimers({ toFake: ['setInterval', 'clearInterval'] });
  vi.spyOn(document, 'visibilityState', 'get').mockReturnValue('visible');
  const signedOut = vi.fn();
  const queries = new QueryClient();
  const invalidate = vi.spyOn(queries, 'invalidateQueries');
  const client = mockClient();
  vi.mocked(client.getSessionInput)
    .mockResolvedValueOnce(input())
    .mockRejectedValueOnce(new ConnectError('closed', code));
  render(page({ client, queries, onUnauthenticated: signedOut }));
  fireEvent.change(screen.getByLabelText('Eligible handoff'), { target: { value: 'handoff-1' } });
  fireEvent.click(screen.getByRole('button', { name: 'Load review choice' }));
  expect(await screen.findByText(sessionInputQuestion)).toBeVisible();
  await advancePoll();
  expect(await screen.findByText(/review is no longer available/i)).toBeVisible();
  expect(screen.queryByRole('region', { name: 'Current review choice' })).toBeNull();
  expect(screen.queryByRole('button', { name: 'Security' })).toBeNull();
  expect(screen.getByLabelText('Eligible handoff')).toHaveValue('');
  expect(screen.getByRole('button', { name: 'Load review choice' })).toBeDisabled();
  expect(
    queries.getQueriesData({ queryKey: ['team-session-input', 'current', projectId, teamId, 'handoff-1'] }),
  ).toEqual([]);
  expect(signedOut).not.toHaveBeenCalled();
  expect(invalidate).toHaveBeenCalledTimes(1);
  expect(invalidate).toHaveBeenCalledWith({ queryKey: ['handoff-activity', 'current', projectId, teamId] });
  await advancePoll();
  expect(client.getSessionInput).toHaveBeenCalledTimes(2);
});

it.each([Code.PermissionDenied, Code.NotFound])(
  'requires a fresh load after answer error %s without replaying the decision',
  async (code) => {
    const client = mockClient();
    vi.mocked(client.answerSessionInput).mockRejectedValueOnce(new ConnectError('closed', code));
    await loadHandoff(client);
    fireEvent.click(screen.getByRole('button', { name: 'Security' }));
    expect(await screen.findByText(/review is no longer available/i)).toBeVisible();
    expect(screen.getByLabelText('Eligible handoff')).toHaveValue('');
    fireEvent.change(screen.getByLabelText('Eligible handoff'), { target: { value: 'handoff-1' } });
    expect(client.getSessionInput).toHaveBeenCalledTimes(1);
    fireEvent.click(screen.getByRole('button', { name: 'Load review choice' }));
    expect(await screen.findByText(sessionInputQuestion)).toBeVisible();
    expect(client.getSessionInput).toHaveBeenCalledTimes(2);
    expect(client.answerSessionInput).toHaveBeenCalledTimes(1);
  },
);

it('can load another handoff after a review becomes unavailable', async () => {
  vi.useFakeTimers({ toFake: ['setInterval', 'clearInterval'] });
  vi.spyOn(document, 'visibilityState', 'get').mockReturnValue('visible');
  let handoff1Reads = 0;
  const client = mockClient({
    getSessionInput: vi.fn(async (request) => {
      if (request.handoffId === 'handoff-1') {
        handoff1Reads += 1;
        if (handoff1Reads === 1) return input();
        throw new ConnectError('denied', Code.PermissionDenied);
      }
      return input({ handoffId: 'handoff-2', requestId: 'req-2' });
    }),
  });
  render(page({ client }));
  fireEvent.change(screen.getByLabelText('Eligible handoff'), { target: { value: 'handoff-1' } });
  fireEvent.click(screen.getByRole('button', { name: 'Load review choice' }));
  expect(await screen.findByText(sessionInputQuestion)).toBeVisible();
  await advancePoll();
  expect(await screen.findByText(/review is no longer available/i)).toBeVisible();
  expect(screen.getByLabelText('Eligible handoff')).toHaveValue('');

  fireEvent.change(screen.getByLabelText('Eligible handoff'), { target: { value: 'handoff-2' } });
  expect(screen.queryByRole('region', { name: 'Current review choice' })).toBeNull();
  fireEvent.click(screen.getByRole('button', { name: 'Load review choice' }));
  expect(await screen.findByText('req-2')).toBeVisible();
  expect(screen.getByText(sessionInputQuestion)).toBeVisible();
  expect(screen.queryByText(/review is no longer available/i)).toBeNull();

  fireEvent.change(screen.getByLabelText('Eligible handoff'), { target: { value: 'handoff-1' } });
  expect(screen.queryByRole('region', { name: 'Current review choice' })).toBeNull();
  expect(screen.queryByText(sessionInputQuestion)).toBeNull();
  fireEvent.click(screen.getByRole('button', { name: 'Load review choice' }));
  expect(await screen.findByRole('alert')).toHaveTextContent('do not have access');
  expect(screen.queryByText(/review is no longer available/i)).toBeNull();
});

it('ignores a late denial after the signed context changes', async () => {
  const queries = new QueryClient();
  const invalidate = vi.spyOn(queries, 'invalidateQueries');
  const client = mockClient();
  let deny!: () => void;
  vi.mocked(client.answerSessionInput).mockImplementationOnce(
    () =>
      new Promise((_, reject) => {
        deny = () => reject(new ConnectError('closed', Code.PermissionDenied));
      }),
  );
  const view = render(page({ client, queries }));
  fireEvent.change(screen.getByLabelText('Eligible handoff'), { target: { value: 'handoff-1' } });
  fireEvent.click(screen.getByRole('button', { name: 'Load review choice' }));
  fireEvent.click(await screen.findByRole('button', { name: 'Security' }));
  await waitFor(() => expect(client.answerSessionInput).toHaveBeenCalledOnce());
  view.rerender(page({ client, queries, tag: 'session-b' }));
  await act(async () => deny());
  expect(screen.queryByText(/review is no longer available/i)).toBeNull();
  expect(invalidate).not.toHaveBeenCalled();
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
