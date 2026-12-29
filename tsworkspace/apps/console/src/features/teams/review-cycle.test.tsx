import { Code, ConnectError } from '@connectrpc/connect';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';

import type { HandoffEntry } from './activity-client';
import {
  canOpenReviewCycle,
  hasReviewCycle,
  ReviewCyclePanel,
  reviewCycleRefresh,
  reviewCycleStepLabels,
  type ReviewCycleClient,
} from './review-cycle';

const pollMs = 30;
const project = 'shop.eu';
const teamId = 'checkout.*';
const reviewHandoffId = 'msg-forward-1';
const automaticTaskId = '0123456789abcdef0123456789abcdef';
const lead = 'agent:quinn';
const implementer = 'agent:remy';
const reviewer = 'agent:sage';

afterEach(() => {
  reviewCycleRefresh.intervalMs = 5_000;
  vi.restoreAllMocks();
});

function entry(overrides: Partial<HandoffEntry> = {}): HandoffEntry {
  return {
    handoffId: 'handoff-1',
    senderAgentId: lead,
    recipientAgentId: implementer,
    status: 'acknowledged',
    replyTo: '',
    revision: 1n,
    timestampMs: 1_700_000_000_000n,
    ...overrides,
  };
}

function reviewCycleEntries(): HandoffEntry[] {
  return [
    entry({ handoffId: 'msg-request-1', senderAgentId: lead, recipientAgentId: implementer, revision: 1n }),
    entry({
      handoffId: 'msg-reply-1',
      senderAgentId: implementer,
      recipientAgentId: lead,
      replyTo: 'msg-request-1',
      revision: 2n,
      timestampMs: 1_700_000_000_001n,
    }),
    entry({
      handoffId: reviewHandoffId,
      senderAgentId: lead,
      recipientAgentId: reviewer,
      revision: 3n,
      timestampMs: 1_700_000_000_002n,
      forwardedFrom: 'msg-reply-1',
      automaticTaskId,
      automaticWorkStatus: 'completed',
      requestedWork: { roleId: 'reviewer', budget: 3n, requiredCapabilities: ['verify'] },
    }),
    entry({
      handoffId: 'msg-reply-2',
      senderAgentId: reviewer,
      recipientAgentId: lead,
      replyTo: reviewHandoffId,
      revision: 4n,
      timestampMs: 1_700_000_000_003n,
    }),
    entry({
      handoffId: 'msg-forward-2',
      senderAgentId: lead,
      recipientAgentId: implementer,
      revision: 5n,
      timestampMs: 1_700_000_000_004n,
      forwardedFrom: 'msg-reply-2',
    }),
    entry({
      handoffId: 'msg-reply-3',
      senderAgentId: implementer,
      recipientAgentId: lead,
      replyTo: 'msg-forward-2',
      revision: 6n,
      timestampMs: 1_700_000_000_005n,
    }),
  ];
}

function client(partial: Partial<ReviewCycleClient> = {}): ReviewCycleClient {
  return {
    getReviewCycle: vi.fn(async () => reviewCycleEntries()),
    ...partial,
  };
}

function panel({
  lookup = client(),
  onUnauthenticated = vi.fn(),
  onDenied = vi.fn(),
  handoffId = reviewHandoffId,
  projectId = project,
  team = teamId,
  queries = new QueryClient(),
}: {
  lookup?: ReviewCycleClient;
  onUnauthenticated?: () => void;
  onDenied?: () => void;
  handoffId?: string;
  projectId?: string;
  team?: string;
  queries?: QueryClient;
} = {}) {
  return (
    <QueryClientProvider client={queries}>
      <ReviewCyclePanel
        project={projectId}
        teamId={team}
        tag="current"
        reviewHandoffId={handoffId}
        client={lookup}
        onUnauthenticated={onUnauthenticated}
        onDenied={onDenied}
      />
    </QueryClientProvider>
  );
}

it('opens review cycle only for an acknowledged private role request with completed Work', () => {
  expect(
    canOpenReviewCycle(
      entry({
        status: 'acknowledged',
        automaticTaskId,
        automaticWorkStatus: 'completed',
        requestedWork: { roleId: 'reviewer', budget: 3n, requiredCapabilities: [] },
      }),
    ),
  ).toBe(true);
  expect(canOpenReviewCycle(entry({ status: 'accepted', automaticTaskId, automaticWorkStatus: 'completed' }))).toBe(
    false,
  );
  expect(
    canOpenReviewCycle(
      entry({
        status: 'acknowledged',
        automaticTaskId,
        automaticWorkStatus: 'claimed',
        requestedWork: { roleId: 'reviewer', budget: 3n, requiredCapabilities: [] },
      }),
    ),
  ).toBe(false);
  expect(
    canOpenReviewCycle(
      entry({
        status: 'acknowledged',
        replyTo: 'msg-prior',
        automaticTaskId,
        automaticWorkStatus: 'completed',
        requestedWork: { roleId: 'reviewer', budget: 3n, requiredCapabilities: [] },
      }),
    ),
  ).toBe(false);
  expect(hasReviewCycle({ getActivity: vi.fn(), controlHandoff: vi.fn(), getHandoffHistory: vi.fn() })).toBe(false);
  expect(
    hasReviewCycle({
      getActivity: vi.fn(),
      controlHandoff: vi.fn(),
      getHandoffHistory: vi.fn(),
      getReviewCycle: vi.fn(),
    }),
  ).toBe(true);
});

it('renders six causal steps with agent direction and handoff ids without private text', async () => {
  const lookup = client();
  render(panel({ lookup }));
  const steps = await screen.findByRole('list', { name: 'Review cycle steps' });
  for (const [index, label] of reviewCycleStepLabels.entries()) {
    expect(within(steps).getByText(label)).toBeVisible();
    const row = within(steps).getAllByRole('listitem')[index]!;
    expect(within(row).getByText(reviewCycleEntries()[index]!.handoffId)).toBeVisible();
  }
  expect(within(steps).getAllByText(lead).length).toBeGreaterThan(0);
  expect(within(steps).getAllByText(/→/).length).toBeGreaterThan(0);
  expect(screen.queryByText(/sealed|message body|private text/i)).toBeNull();
  expect(lookup.getReviewCycle).toHaveBeenCalled();
  expect(lookup.getReviewCycle).toHaveBeenLastCalledWith(expect.objectContaining({ project, teamId, reviewHandoffId }));
});

it('keeps not-found and incomplete soft without claiming failure and hides data on error', async () => {
  const missing = client({
    getReviewCycle: vi.fn(async () => {
      throw new ConnectError('gone', Code.NotFound);
    }),
  });
  const missingView = render(panel({ lookup: missing }));
  expect(await screen.findByText('No complete review cycle is available for this handoff.')).toBeVisible();
  expect(screen.queryByRole('alert')).toBeNull();
  expect(screen.queryByRole('list', { name: 'Review cycle steps' })).toBeNull();
  missingView.unmount();

  const incomplete = client({ getReviewCycle: vi.fn(async () => reviewCycleEntries().slice(0, 4)) });
  const incompleteView = render(panel({ lookup: incomplete }));
  expect(await screen.findByText('The review cycle is incomplete.')).toBeVisible();
  expect(screen.queryByRole('list', { name: 'Review cycle steps' })).toBeNull();
  incompleteView.unmount();

  const broken = client({
    getReviewCycle: vi.fn(async () => {
      throw new ConnectError('corrupt', Code.DataLoss);
    }),
  });
  render(panel({ lookup: broken }));
  expect(await screen.findByText('Review cycle details are unavailable.')).toBeVisible();
  expect(screen.queryByRole('list', { name: 'Review cycle steps' })).toBeNull();
  expect(screen.queryByText('msg-request-1')).toBeNull();
});

it('notifies the parent on authentication or permission loss and hides the timeline', async () => {
  const onUnauthenticated = vi.fn();
  const onDenied = vi.fn();
  const signedOut = client({
    getReviewCycle: vi.fn(async () => {
      throw new ConnectError('expired', Code.Unauthenticated);
    }),
  });
  const view = render(panel({ lookup: signedOut, onUnauthenticated, onDenied }));
  await waitFor(() => expect(onUnauthenticated).toHaveBeenCalledOnce());
  expect(onDenied).not.toHaveBeenCalled();
  expect(screen.queryByRole('region', { name: 'Review cycle' })).toBeNull();

  const denied = client({
    getReviewCycle: vi.fn(async () => {
      throw new ConnectError('denied', Code.PermissionDenied);
    }),
  });
  view.rerender(panel({ lookup: denied, onUnauthenticated, onDenied }));
  expect(await screen.findByRole('alert')).toHaveTextContent('do not have access');
  await waitFor(() => expect(onDenied).toHaveBeenCalledOnce());
  expect(screen.queryByRole('list', { name: 'Review cycle steps' })).toBeNull();
});

it('resets the query scope when the review handoff changes', async () => {
  const queries = new QueryClient();
  const lookup = client({
    getReviewCycle: vi.fn(async ({ reviewHandoffId }) =>
      reviewCycleEntries().map((item, index) => (index === 2 ? { ...item, handoffId: reviewHandoffId } : item)),
    ),
  });
  const view = render(panel({ lookup, handoffId: 'msg-forward-1', queries }));
  const first = await screen.findByRole('region', { name: 'Review cycle' });
  expect(within(first).getAllByText('msg-forward-1').length).toBeGreaterThan(0);
  view.rerender(panel({ lookup, handoffId: 'msg-other-review', queries }));
  await waitFor(() =>
    expect(lookup.getReviewCycle).toHaveBeenLastCalledWith(
      expect.objectContaining({ reviewHandoffId: 'msg-other-review' }),
    ),
  );
  const next = await screen.findByRole('region', { name: 'Review cycle' });
  expect(within(next).getAllByText('msg-other-review').length).toBeGreaterThan(0);
});

it('hides a six-step payload whose review request does not match the scoped handoff', async () => {
  const lookup = client({
    getReviewCycle: vi.fn(async () =>
      reviewCycleEntries().map((item, index) => (index === 2 ? { ...item, handoffId: 'msg-replaced-review' } : item)),
    ),
  });
  render(panel({ lookup, handoffId: reviewHandoffId }));
  expect(await screen.findByText('Review cycle details are unavailable.')).toBeVisible();
  expect(screen.queryByRole('list', { name: 'Review cycle steps' })).toBeNull();
  expect(screen.queryByText('Original assignment')).toBeNull();
  expect(screen.queryByText('msg-request-1')).toBeNull();
  expect(screen.queryByText('msg-replaced-review')).toBeNull();
  expect(screen.getByText(reviewHandoffId)).toBeVisible();
});

it('ignores a late review cycle after switching projects and teams', async () => {
  let release!: (value: HandoffEntry[]) => void;
  const pending = new Promise<HandoffEntry[]>((resolve) => {
    release = resolve;
  });
  const queries = new QueryClient();
  const lookup = client({
    getReviewCycle: vi.fn(async ({ project: projectId }) => {
      if (projectId === 'project-a') return pending;
      return reviewCycleEntries();
    }),
  });
  const view = render(panel({ lookup, projectId: 'project-a', team: 'team-a', handoffId: reviewHandoffId, queries }));
  expect(await screen.findByText('Loading review cycle…')).toBeVisible();
  view.rerender(panel({ lookup, projectId: 'project-b', team: 'team-b', handoffId: reviewHandoffId, queries }));
  const steps = await screen.findByRole('list', { name: 'Review cycle steps' });
  expect(within(steps).getByText('msg-request-1')).toBeVisible();
  await act(async () => {
    release(
      reviewCycleEntries().map((item, index) => (index === 0 ? { ...item, handoffId: 'stale-from-project-a' } : item)),
    );
  });
  expect(screen.queryByText('stale-from-project-a')).toBeNull();
  expect(within(screen.getByRole('list', { name: 'Review cycle steps' })).getByText('msg-request-1')).toBeVisible();
  expect(lookup.getReviewCycle).toHaveBeenCalledWith(
    expect.objectContaining({ project: 'project-b', teamId: 'team-b', reviewHandoffId }),
  );
});

it('refreshes on demand without inventing private bodies', async () => {
  reviewCycleRefresh.intervalMs = 60_000;
  const lookup = client();
  render(panel({ lookup }));
  await screen.findByRole('list', { name: 'Review cycle steps' });
  const before = vi.mocked(lookup.getReviewCycle).mock.calls.length;
  fireEvent.click(screen.getByRole('button', { name: 'Refresh cycle' }));
  await waitFor(() => expect(vi.mocked(lookup.getReviewCycle).mock.calls.length).toBeGreaterThan(before));
  expect(screen.queryByText(/sealed|message body/i)).toBeNull();
});

it('polls GetReviewCycle while visible and stops when the tab is hidden', async () => {
  reviewCycleRefresh.intervalMs = pollMs;
  const visibility = vi.spyOn(document, 'visibilityState', 'get').mockReturnValue('visible');
  const lookup = client({
    getReviewCycle: vi.fn().mockResolvedValueOnce(reviewCycleEntries()).mockResolvedValue(reviewCycleEntries()),
  });
  render(panel({ lookup }));
  await screen.findByRole('list', { name: 'Review cycle steps' });
  await waitFor(() => expect(vi.mocked(lookup.getReviewCycle).mock.calls.length).toBeGreaterThanOrEqual(2));

  const callsWhileVisible = vi.mocked(lookup.getReviewCycle).mock.calls.length;
  visibility.mockReturnValue('hidden');
  fireEvent(document, new Event('visibilitychange'));
  await act(() => new Promise((resolve) => setTimeout(resolve, pollMs * 3)));
  expect(lookup.getReviewCycle).toHaveBeenCalledTimes(callsWhileVisible);
});

it('clears all six rows when a later poll returns NotFound for the same review id', async () => {
  reviewCycleRefresh.intervalMs = pollMs;
  vi.spyOn(document, 'visibilityState', 'get').mockReturnValue('visible');
  const lookup = client({
    getReviewCycle: vi
      .fn()
      .mockResolvedValueOnce(reviewCycleEntries())
      .mockRejectedValue(new ConnectError('archived implementer', Code.NotFound)),
  });
  render(panel({ lookup, handoffId: reviewHandoffId }));
  const steps = await screen.findByRole('list', { name: 'Review cycle steps' });
  for (const label of reviewCycleStepLabels) {
    expect(within(steps).getByText(label)).toBeVisible();
  }
  expect(within(steps).getByText('msg-request-1')).toBeVisible();
  expect(within(steps).getByText('msg-reply-3')).toBeVisible();

  expect(await screen.findByText('No complete review cycle is available for this handoff.')).toBeVisible();
  expect(screen.queryByRole('list', { name: 'Review cycle steps' })).toBeNull();
  expect(screen.queryByText('Original assignment')).toBeNull();
  expect(screen.queryByText('msg-request-1')).toBeNull();
  expect(screen.queryByText('msg-reply-3')).toBeNull();
  expect(screen.queryByRole('alert')).toBeNull();
  expect(vi.mocked(lookup.getReviewCycle).mock.calls.every((call) => call[0].reviewHandoffId === reviewHandoffId)).toBe(
    true,
  );
});
