import { Code, ConnectError } from '@connectrpc/connect';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';

import type { HandoffEntry } from './activity-client';
import type { JobClient, JobPanelDef, JobSnapshot, JobStepDef } from './job-client';
import type { WorkClient, WorkSnapshot } from './work-client';
import { TeamWorkPanel, workRefresh } from './work-panel';

const projectId = 'shop.eu';
const teamId = 'checkout.*';
const taskId = 'verify-r17';
const jobId = 'pipeline-r17';

function workSnapshot(overrides: Partial<WorkSnapshot> = {}): WorkSnapshot {
  return {
    taskId,
    revision: 9007199254740993n,
    status: 'offered',
    offerId: 'offer-1',
    roleId: 'tester',
    correlationId: 'corr-1',
    evidenceRef: 'ev-1',
    requiredCapabilities: ['payments.test'],
    offerBudget: 30n,
    claimExpiresAtMs: 0n,
    claimBudget: 0n,
    fencingToken: 0n,
    holderId: '',
    resultId: '',
    resultCorrelationId: '',
    resultEvidenceRef: '',
    privateRecipientAgentId: '',
    ...overrides,
  };
}

function jobSnapshot(overrides: Partial<JobSnapshot> = {}): JobSnapshot {
  return {
    jobId,
    revision: 7n,
    status: 'open',
    plan: {
      requestId: 'req-1',
      steps: [{ stepId: 'verify', assigneeAgentId: 'agent:kit', dependsOn: [] }],
      panels: [
        {
          panelId: 'review',
          requiredReviewerIds: ['agent:ada', 'agent:sol'],
          quorum: 2,
          dependsOn: [{ kind: 'step', stepId: 'verify' }],
        },
      ],
    },
    steps: [
      {
        stepId: 'verify',
        assigneeAgentId: 'agent:kit',
        status: 'active',
        resultId: '',
        evidenceRef: '',
      },
    ],
    panels: [
      {
        panelId: 'review',
        requiredReviewerIds: ['agent:ada', 'agent:sol'],
        quorum: 2,
        status: 'pending',
        reviews: [],
      },
    ],
    ...overrides,
  };
}

function mockWork(partial: Partial<WorkClient> = {}): WorkClient {
  return {
    getWork: vi.fn(async () => workSnapshot()),
    offerWork: vi.fn(async () => workSnapshot()),
    offerPrivateWork: vi.fn(async (input) =>
      workSnapshot({ privateRecipientAgentId: input.recipientAgentId, correlationId: input.correlationId }),
    ),
    cancelWork: vi.fn(async () => workSnapshot({ status: 'cancelled', revision: 9007199254740994n })),
    ...partial,
  };
}

function mockJobs(partial: Partial<JobClient> = {}): JobClient {
  return {
    getJob: vi.fn(async () => jobSnapshot()),
    openJob: vi.fn(async () => jobSnapshot()),
    cancelJob: vi.fn(async () => jobSnapshot({ status: 'cancelled', revision: 8n })),
    ...partial,
  };
}

function activityEntry(overrides: Partial<HandoffEntry> = {}): HandoffEntry {
  return {
    handoffId: 'msg-private-1',
    senderAgentId: 'agent:quinn',
    recipientAgentId: 'agent:remy',
    status: 'accepted',
    replyTo: '',
    revision: 1n,
    timestampMs: 1_700_000_000_000n,
    ...overrides,
  };
}

function page({
  work = mockWork(),
  jobs = mockJobs(),
  project = projectId,
  team = teamId,
  admin = true,
  activityEntries,
  onUnauthenticated = vi.fn(),
}: {
  work?: WorkClient;
  jobs?: JobClient;
  project?: string;
  team?: string;
  admin?: boolean;
  activityEntries?: readonly HandoffEntry[];
  onUnauthenticated?: () => void;
} = {}) {
  return (
    <QueryClientProvider client={new QueryClient()}>
      <TeamWorkPanel
        project={project}
        teamId={team}
        admin={admin}
        work={work}
        jobs={jobs}
        activityEntries={activityEntries}
        onUnauthenticated={onUnauthenticated}
      />
    </QueryClientProvider>
  );
}

async function viewWork(work: WorkClient, id = taskId) {
  render(page({ work }));
  fireEvent.change(screen.getByLabelText('Task ID'), { target: { value: id } });
  fireEvent.click(screen.getByRole('button', { name: 'View work' }));
  await screen.findByText('offer-1');
}

async function viewJob(jobs: JobClient, id = jobId) {
  render(page({ jobs }));
  fireEvent.change(screen.getByLabelText('Job ID'), { target: { value: id } });
  fireEvent.click(screen.getByRole('button', { name: 'View job' }));
  await screen.findByRole('list', { name: 'Job steps' });
}

afterEach(() => {
  workRefresh.intervalMs = 5_000;
  vi.useRealTimers();
  vi.restoreAllMocks();
  expect(window.localStorage.length).toBe(0);
  expect(window.sessionStorage.length).toBe(0);
});

it('shows offered work fields without browser storage or authority controls', async () => {
  const work = mockWork();
  await viewWork(work);
  expect(work.getWork).toHaveBeenCalledWith(expect.objectContaining({ project: projectId, teamId, taskId }));
  expect(screen.getByText('tester')).toBeVisible();
  expect(screen.getByText('corr-1')).toBeVisible();
  expect(screen.getByText(/payments\.test/)).toBeVisible();
  expect(screen.getByText('30')).toBeVisible();
  expect(screen.queryByLabelText(/json/i)).toBeNull();
});

it('hides offer, open and cancel controls for non-admin viewers', async () => {
  const work = mockWork();
  const jobs = mockJobs();
  render(page({ work, jobs, admin: false }));
  expect(screen.queryByRole('button', { name: 'Offer work' })).toBeNull();
  expect(screen.queryByRole('button', { name: 'Open job' })).toBeNull();
  fireEvent.change(screen.getByLabelText('Task ID'), { target: { value: taskId } });
  fireEvent.click(screen.getByRole('button', { name: 'View work' }));
  await screen.findByText('offer-1');
  expect(screen.queryByRole('button', { name: 'Cancel work' })).toBeNull();
  fireEvent.change(screen.getByLabelText('Job ID'), { target: { value: jobId } });
  fireEvent.click(screen.getByRole('button', { name: 'View job' }));
  await screen.findByRole('list', { name: 'Job steps' });
  expect(screen.queryByRole('button', { name: 'Cancel job' })).toBeNull();
});

it('fills correlation from an eligible pending private request without offering or showing private text', async () => {
  const work = mockWork({
    getWork: vi.fn(async () =>
      workSnapshot({ status: 'missing', revision: 0n, offerId: '', roleId: '', correlationId: '', evidenceRef: '' }),
    ),
  });
  const entries = [
    activityEntry(),
    activityEntry({
      handoffId: 'msg-reply',
      replyTo: 'msg-private-1',
      status: 'queued',
      senderAgentId: 'agent:remy',
      recipientAgentId: 'agent:quinn',
    }),
    activityEntry({ handoffId: 'msg-cancelled', status: 'cancelled' }),
    activityEntry({ handoffId: 'msg-acked', status: 'acknowledged' }),
    activityEntry({
      handoffId: 'msg-queued',
      status: 'queued',
      senderAgentId: 'agent:ada',
      recipientAgentId: 'agent:sol',
    }),
  ];
  render(page({ work, activityEntries: entries }));
  const picker = screen.getByRole('combobox', { name: 'Pending private request' });
  expect(
    within(picker).getByRole('option', { name: /agent:quinn → agent:remy · accepted · msg-private-1/ }),
  ).toBeVisible();
  expect(within(picker).getByRole('option', { name: /agent:ada → agent:sol · queued · msg-queued/ })).toBeVisible();
  expect(within(picker).queryByRole('option', { name: /msg-reply/ })).toBeNull();
  expect(within(picker).queryByRole('option', { name: /msg-cancelled/ })).toBeNull();
  expect(within(picker).queryByRole('option', { name: /msg-acked/ })).toBeNull();
  expect(screen.queryByText(/private body|sealed|ciphertext/i)).toBeNull();
  fireEvent.change(picker, { target: { value: 'msg-private-1' } });
  expect(screen.getByLabelText('Correlation ID')).toHaveValue('msg-private-1');
  expect(screen.getByLabelText('Role ID')).toHaveValue('');
  expect(screen.getByLabelText('Budget')).toHaveValue('');
  expect(screen.queryByLabelText('Requested work terms')).toBeNull();
  expect(work.offerWork).not.toHaveBeenCalled();
  expect(work.offerPrivateWork).not.toHaveBeenCalled();
  fireEvent.change(screen.getByLabelText('Correlation ID'), { target: { value: 'manual-corr' } });
  expect(screen.getByLabelText('Correlation ID')).toHaveValue('manual-corr');
  expect(picker).toHaveValue('');
  expect(screen.getByText(/Manual correlation stays open to eligible workers/)).toBeVisible();
  expect(work.offerWork).not.toHaveBeenCalled();
  expect(work.offerPrivateWork).not.toHaveBeenCalled();
});

it('shows read-only requested work and copies it into the offer draft only on explicit action', async () => {
  const work = mockWork({
    getWork: vi.fn(async () =>
      workSnapshot({ status: 'missing', revision: 0n, offerId: '', roleId: '', correlationId: '', evidenceRef: '' }),
    ),
  });
  const entries = [
    activityEntry({
      requestedWork: { roleId: 'reviewer', budget: 40n, requiredCapabilities: ['payments.review'] },
    }),
    activityEntry({
      handoffId: 'msg-empty-caps',
      senderAgentId: 'agent:ada',
      recipientAgentId: 'agent:sol',
      status: 'queued',
      requestedWork: { roleId: 'scribe', budget: 1n, requiredCapabilities: [] },
    }),
  ];
  render(page({ work, activityEntries: entries }));
  const picker = screen.getByRole('combobox', { name: 'Pending private request' });
  fireEvent.change(picker, { target: { value: 'msg-private-1' } });
  expect(screen.getByLabelText('Correlation ID')).toHaveValue('msg-private-1');
  expect(screen.getByLabelText('Role ID')).toHaveValue('');
  expect(screen.getByLabelText('Budget')).toHaveValue('');
  expect(work.offerWork).not.toHaveBeenCalled();
  expect(work.offerPrivateWork).not.toHaveBeenCalled();
  const terms = screen.getByLabelText('Requested work terms');
  expect(within(terms).getByText('Requested role')).toBeVisible();
  expect(within(terms).getByText('reviewer')).toBeVisible();
  expect(within(terms).getByText('Requested budget')).toBeVisible();
  expect(within(terms).getByText('40')).toBeVisible();
  expect(within(terms).getByText('Intended Agent')).toBeVisible();
  expect(within(terms).getByText('agent:remy')).toBeVisible();
  expect(within(terms).getByText('Requested capabilities')).toBeVisible();
  expect(within(terms).getByText('payments.review')).toBeVisible();
  expect(screen.getByText(/can claim this offer/)).toHaveTextContent('agent:remy');
  fireEvent.click(screen.getByRole('button', { name: 'Use requested terms for offer draft' }));
  expect(screen.getByLabelText('Role ID')).toHaveValue('reviewer');
  expect(screen.getByLabelText('Budget')).toHaveValue('40');
  expect(screen.getByRole('button', { name: 'Remove payments.review' })).toBeVisible();
  expect(screen.getByText(/Copied the requested terms/)).toBeVisible();
  expect(work.offerWork).not.toHaveBeenCalled();
  expect(work.offerPrivateWork).not.toHaveBeenCalled();
  fireEvent.change(screen.getByLabelText('Budget'), { target: { value: '20' } });
  fireEvent.change(picker, { target: { value: 'msg-empty-caps' } });
  expect(screen.getByLabelText('Correlation ID')).toHaveValue('msg-empty-caps');
  expect(screen.getByLabelText('Role ID')).toHaveValue('');
  expect(screen.getByLabelText('Budget')).toHaveValue('');
  expect(screen.queryByRole('button', { name: 'Remove payments.review' })).toBeNull();
  expect(screen.queryByText(/Copied the requested terms/)).toBeNull();
  const emptyTerms = screen.getByLabelText('Requested work terms');
  expect(within(emptyTerms).getByText('scribe')).toBeVisible();
  expect(within(emptyTerms).getByText('1')).toBeVisible();
  expect(within(emptyTerms).getByText('agent:sol')).toBeVisible();
  expect(within(emptyTerms).getByText('None')).toBeVisible();
  expect(screen.getByText(/can claim this offer/)).toHaveTextContent('agent:sol');
  expect(work.offerWork).not.toHaveBeenCalled();
  expect(work.offerPrivateWork).not.toHaveBeenCalled();
});

it('clears applied requested terms when the selected request leaves activity', async () => {
  const work = mockWork();
  const queries = new QueryClient();
  const withRequest = [
    activityEntry({
      requestedWork: { roleId: 'reviewer', budget: 12n, requiredCapabilities: ['cap.a'] },
    }),
  ];
  const view = render(
    <QueryClientProvider client={queries}>
      <TeamWorkPanel
        project={projectId}
        teamId={teamId}
        admin
        work={work}
        jobs={mockJobs()}
        activityEntries={withRequest}
        onUnauthenticated={vi.fn()}
      />
    </QueryClientProvider>,
  );
  fireEvent.change(screen.getByRole('combobox', { name: 'Pending private request' }), {
    target: { value: 'msg-private-1' },
  });
  fireEvent.click(screen.getByRole('button', { name: 'Use requested terms for offer draft' }));
  expect(screen.getByLabelText('Role ID')).toHaveValue('reviewer');
  expect(screen.getByLabelText('Budget')).toHaveValue('12');
  view.rerender(
    <QueryClientProvider client={queries}>
      <TeamWorkPanel
        project={projectId}
        teamId={teamId}
        admin
        work={work}
        jobs={mockJobs()}
        activityEntries={[activityEntry({ handoffId: 'msg-private-1', status: 'acknowledged' })]}
        onUnauthenticated={vi.fn()}
      />
    </QueryClientProvider>,
  );
  await waitFor(() => expect(screen.getByLabelText('Correlation ID')).toHaveValue(''));
  expect(screen.queryByLabelText('Requested work terms')).toBeNull();
  expect(screen.getByLabelText('Role ID')).toHaveValue('');
  expect(screen.getByLabelText('Budget')).toHaveValue('');
  expect(screen.queryByRole('button', { name: 'Remove cap.a' })).toBeNull();
  expect(screen.queryByText(/Copied the requested terms/)).toBeNull();
  expect(work.offerWork).not.toHaveBeenCalled();
  expect(work.offerPrivateWork).not.toHaveBeenCalled();
});

it('clears a selected pending request after it leaves current activity', async () => {
  const work = mockWork();
  const queries = new QueryClient();
  const view = render(
    <QueryClientProvider client={queries}>
      <TeamWorkPanel
        project={projectId}
        teamId={teamId}
        admin
        work={work}
        jobs={mockJobs()}
        activityEntries={[activityEntry()]}
        onUnauthenticated={vi.fn()}
      />
    </QueryClientProvider>,
  );
  fireEvent.change(screen.getByRole('combobox', { name: 'Pending private request' }), {
    target: { value: 'msg-private-1' },
  });
  expect(screen.getByLabelText('Correlation ID')).toHaveValue('msg-private-1');
  view.rerender(
    <QueryClientProvider client={queries}>
      <TeamWorkPanel
        project={projectId}
        teamId={teamId}
        admin
        work={work}
        jobs={mockJobs()}
        activityEntries={[activityEntry({ handoffId: 'msg-private-1', status: 'acknowledged' })]}
        onUnauthenticated={vi.fn()}
      />
    </QueryClientProvider>,
  );
  await waitFor(() => expect(screen.getByLabelText('Correlation ID')).toHaveValue(''));
  expect(screen.queryByRole('combobox', { name: 'Pending private request' })).toBeNull();
  expect(screen.getByText(/No eligible pending private requests/)).toBeVisible();
});

it('offers a selected private request through offerPrivateWork and keeps the bound recipient on retry', async () => {
  let fail!: (reason: ConnectError) => void;
  const result = new Promise<WorkSnapshot>((_, reject) => {
    fail = reject;
  });
  const privateOffer = workSnapshot({
    privateRecipientAgentId: 'agent:remy',
    correlationId: 'msg-private-1',
  });
  const work = mockWork({
    offerPrivateWork: vi.fn().mockReturnValueOnce(result).mockResolvedValueOnce(privateOffer),
    getWork: vi.fn(async () => privateOffer),
  });
  const view = render(page({ work, activityEntries: [activityEntry()] }));
  fireEvent.change(screen.getByLabelText('Task ID'), { target: { value: taskId } });
  fireEvent.change(screen.getByLabelText('Role ID'), { target: { value: 'tester' } });
  fireEvent.change(screen.getByLabelText('Evidence reference'), { target: { value: 'ev-1' } });
  fireEvent.change(screen.getByRole('combobox', { name: 'Pending private request' }), {
    target: { value: 'msg-private-1' },
  });
  expect(screen.getByText(/can claim this offer/)).toHaveTextContent('agent:remy');
  expect(screen.getByText(/bound to the selected private recipient/)).toBeVisible();
  fireEvent.click(screen.getByRole('button', { name: 'Offer work' }));
  await waitFor(() => expect(work.offerPrivateWork).toHaveBeenCalledTimes(1));
  expect(work.offerWork).not.toHaveBeenCalled();
  const submitted = vi.mocked(work.offerPrivateWork).mock.calls[0][0];
  expect(submitted).toMatchObject({
    project: projectId,
    teamId,
    taskId,
    roleId: 'tester',
    correlationId: 'msg-private-1',
    evidenceRef: 'ev-1',
    recipientAgentId: 'agent:remy',
    budget: 0n,
  });
  view.rerender(page({ work, activityEntries: [] }));
  expect(screen.getByLabelText('Correlation ID')).toBeDisabled();
  expect(screen.getByText(/This request left/)).toBeVisible();
  expect(screen.getByText(/can claim this offer/)).toHaveTextContent('agent:remy');
  fail(new ConnectError('temporary', Code.Unavailable));
  expect(await screen.findByRole('alert')).toHaveTextContent('unavailable');
  expect(screen.getByText('Offer ID ' + submitted.offerId)).toBeVisible();
  expect(screen.getByRole('button', { name: 'Offer work' })).toBeDisabled();
  view.rerender(page({ work, activityEntries: [activityEntry()] }));
  fireEvent.click(screen.getByRole('button', { name: 'Offer work' }));
  await waitFor(() => expect(work.offerPrivateWork).toHaveBeenCalledTimes(2));
  expect(vi.mocked(work.offerPrivateWork).mock.calls[1][0]).toEqual(submitted);
  expect(work.offerWork).not.toHaveBeenCalled();
  expect(await screen.findByText('Private recipient')).toBeVisible();
  expect(screen.getAllByText('agent:remy').length).toBeGreaterThan(0);
});

it('shows the private recipient in a work snapshot and omits it for public offers', async () => {
  const work = mockWork({
    getWork: vi
      .fn()
      .mockResolvedValueOnce(workSnapshot({ privateRecipientAgentId: 'agent:remy' }))
      .mockResolvedValueOnce(workSnapshot()),
  });
  await viewWork(work);
  expect(screen.getByText('Private recipient')).toBeVisible();
  expect(screen.getByText('agent:remy')).toBeVisible();
  fireEvent.click(screen.getByRole('button', { name: 'Refresh work' }));
  await waitFor(() => expect(screen.queryByText('Private recipient')).toBeNull());
});

it('offers copied requested terms privately with stable retries while a pending request goes stale', async () => {
  let fail!: (reason: ConnectError) => void;
  const result = new Promise<WorkSnapshot>((_, reject) => {
    fail = reject;
  });
  const work = mockWork({
    offerPrivateWork: vi
      .fn()
      .mockReturnValueOnce(result)
      .mockResolvedValueOnce(workSnapshot({ privateRecipientAgentId: 'agent:remy', correlationId: 'msg-private-1' })),
    getWork: vi.fn(async () =>
      workSnapshot({ status: 'missing', revision: 0n, offerId: '', roleId: '', correlationId: '', evidenceRef: '' }),
    ),
  });
  const entry = activityEntry({
    requestedWork: { roleId: 'reviewer', budget: 40n, requiredCapabilities: ['payments.review'] },
  });
  const view = render(page({ work, activityEntries: [entry] }));
  fireEvent.change(screen.getByLabelText('Task ID'), { target: { value: taskId } });
  fireEvent.change(screen.getByLabelText('Evidence reference'), { target: { value: 'ev-1' } });
  fireEvent.change(screen.getByRole('combobox', { name: 'Pending private request' }), {
    target: { value: 'msg-private-1' },
  });
  fireEvent.click(screen.getByRole('button', { name: 'Use requested terms for offer draft' }));
  fireEvent.click(screen.getByRole('button', { name: 'Offer work' }));
  await waitFor(() => expect(work.offerPrivateWork).toHaveBeenCalledTimes(1));
  expect(work.offerWork).not.toHaveBeenCalled();
  const submitted = vi.mocked(work.offerPrivateWork).mock.calls[0][0];
  expect(submitted).toMatchObject({
    roleId: 'reviewer',
    correlationId: 'msg-private-1',
    evidenceRef: 'ev-1',
    requiredCapabilities: ['payments.review'],
    budget: 40n,
    recipientAgentId: 'agent:remy',
  });
  view.rerender(page({ work, activityEntries: [] }));
  expect(screen.getByLabelText('Role ID')).toHaveValue('reviewer');
  expect(screen.getByLabelText('Budget')).toHaveValue('40');
  expect(screen.getByText(/This request left/)).toBeVisible();
  expect(screen.getByText(/can claim this offer/)).toHaveTextContent('agent:remy');
  expect(screen.queryByLabelText('Requested work terms')).toBeNull();
  fail(new ConnectError('temporary', Code.Unavailable));
  expect(await screen.findByRole('alert')).toHaveTextContent('unavailable');
  expect(screen.getByText('Offer ID ' + submitted.offerId)).toBeVisible();
  view.rerender(page({ work, activityEntries: [entry] }));
  fireEvent.click(screen.getByRole('button', { name: 'Offer work' }));
  await waitFor(() => expect(work.offerPrivateWork).toHaveBeenCalledTimes(2));
  expect(vi.mocked(work.offerPrivateWork).mock.calls[1][0]).toEqual(submitted);
  expect(work.offerWork).not.toHaveBeenCalled();
});

it('offers legacy private requests without terms through offerPrivateWork', async () => {
  const work = mockWork({
    getWork: vi.fn(async () =>
      workSnapshot({ status: 'missing', revision: 0n, offerId: '', roleId: '', correlationId: '', evidenceRef: '' }),
    ),
  });
  render(page({ work, activityEntries: [activityEntry()] }));
  fireEvent.change(screen.getByLabelText('Task ID'), { target: { value: taskId } });
  fireEvent.change(screen.getByLabelText('Role ID'), { target: { value: 'tester' } });
  fireEvent.change(screen.getByLabelText('Evidence reference'), { target: { value: 'ev-1' } });
  fireEvent.change(screen.getByLabelText('Budget'), { target: { value: '5' } });
  fireEvent.change(screen.getByRole('combobox', { name: 'Pending private request' }), {
    target: { value: 'msg-private-1' },
  });
  fireEvent.click(screen.getByRole('button', { name: 'Offer work' }));
  await waitFor(() => expect(work.offerPrivateWork).toHaveBeenCalledTimes(1));
  expect(vi.mocked(work.offerPrivateWork).mock.calls[0][0]).toMatchObject({
    correlationId: 'msg-private-1',
    recipientAgentId: 'agent:remy',
    budget: 5n,
  });
  expect(work.offerWork).not.toHaveBeenCalled();
});

it('keeps manual correlation on the general offerWork route with stable retries', async () => {
  const work = mockWork({
    offerWork: vi
      .fn()
      .mockRejectedValueOnce(new ConnectError('temporary', Code.Unavailable))
      .mockResolvedValueOnce(workSnapshot()),
    getWork: vi.fn(async () =>
      workSnapshot({ status: 'missing', revision: 0n, offerId: '', roleId: '', correlationId: '', evidenceRef: '' }),
    ),
  });
  render(page({ work }));
  fireEvent.change(screen.getByLabelText('Task ID'), { target: { value: taskId } });
  fireEvent.change(screen.getByLabelText('Role ID'), { target: { value: 'tester' } });
  fireEvent.change(screen.getByLabelText('Correlation ID'), { target: { value: 'corr-1' } });
  fireEvent.change(screen.getByLabelText('Evidence reference'), { target: { value: 'ev-1' } });
  expect(screen.getByText(/blank or zero budget/)).toBeVisible();
  expect(screen.getByText(/Manual correlation stays open to eligible workers/)).toBeVisible();
  fireEvent.change(screen.getByLabelText('Budget'), { target: { value: '30' } });
  expect(screen.getByText(/full budget fits their remaining capacity/)).toBeVisible();
  fireEvent.change(screen.getByLabelText('Required capability'), { target: { value: 'payments.test' } });
  fireEvent.click(screen.getByRole('button', { name: 'Add capability' }));
  fireEvent.click(screen.getByRole('button', { name: 'Offer work' }));
  expect(await screen.findByRole('alert')).toHaveTextContent('unavailable');
  fireEvent.click(screen.getByRole('button', { name: 'Offer work' }));
  await waitFor(() => expect(work.offerWork).toHaveBeenCalledTimes(2));
  expect(work.offerPrivateWork).not.toHaveBeenCalled();
  const first = vi.mocked(work.offerWork).mock.calls[0][0];
  const second = vi.mocked(work.offerWork).mock.calls[1][0];
  expect(first).toMatchObject({
    project: projectId,
    teamId,
    taskId,
    roleId: 'tester',
    correlationId: 'corr-1',
    evidenceRef: 'ev-1',
    requiredCapabilities: ['payments.test'],
    budget: 30n,
  });
  expect(first).not.toHaveProperty('recipientAgentId');
  expect(first.offerId).toMatch(/^[0-9a-f-]{36}$/);
  expect(second.offerId).toBe(first.offerId);
  expect(first).not.toHaveProperty('caller');
  expect(first).not.toHaveProperty('authority');
  expect(screen.queryByText('Private recipient')).toBeNull();
});

it('requires another confirmation if a worker claims the offer while the dialog is open', async () => {
  const queries = new QueryClient();
  const work = mockWork();
  render(
    <QueryClientProvider client={queries}>
      <TeamWorkPanel
        project={projectId}
        teamId={teamId}
        admin
        work={work}
        jobs={mockJobs()}
        onUnauthenticated={vi.fn()}
      />
    </QueryClientProvider>,
  );
  fireEvent.change(screen.getByLabelText('Task ID'), { target: { value: taskId } });
  fireEvent.click(screen.getByRole('button', { name: 'View work' }));
  fireEvent.click(await screen.findByRole('button', { name: 'Cancel work' }));
  const dialog = within(await screen.findByRole('dialog'));
  expect(dialog.getByText(/revision 9007199254740993/)).toBeVisible();

  act(() => {
    queries.setQueryData(
      ['team-work', projectId, teamId, taskId],
      workSnapshot({
        revision: 9007199254740994n,
        status: 'claimed',
        holderId: 'agent:remy',
        fencingToken: 3n,
        claimBudget: 2n,
        claimExpiresAtMs: BigInt(Date.now() + 60_000),
      }),
    );
  });
  expect(await dialog.findByRole('alert')).toHaveTextContent(/changed/);
  expect(dialog.getByRole('button', { name: 'Confirm cancel' })).toBeDisabled();
  expect(work.cancelWork).not.toHaveBeenCalled();
  fireEvent.click(dialog.getByRole('button', { name: 'Back' }));
  fireEvent.click(await screen.findByRole('button', { name: 'Cancel work' }));
  const current = within(await screen.findByRole('dialog'));
  expect(current.getByText(/revision 9007199254740994/)).toBeVisible();
  fireEvent.click(current.getByRole('button', { name: 'Confirm cancel' }));
  await waitFor(() =>
    expect(work.cancelWork).toHaveBeenCalledWith(
      expect.objectContaining({ taskId, expectedRevision: 9007199254740994n, fencingToken: 3n }),
    ),
  );
});

it('cancels claimed work with the observed revision and fencing token', async () => {
  const work = mockWork({
    getWork: vi
      .fn()
      .mockResolvedValueOnce(
        workSnapshot({
          status: 'claimed',
          claimExpiresAtMs: 1893456000000n,
          claimBudget: 3n,
          fencingToken: 9n,
          holderId: 'agent:kit',
        }),
      )
      .mockResolvedValueOnce(workSnapshot({ status: 'cancelled', revision: 9007199254740994n })),
  });
  await viewWork(work);
  expect(screen.getByText('Reserved against Agent capacity')).toBeVisible();
  expect(screen.getByText('3')).toBeVisible();
  fireEvent.click(screen.getByRole('button', { name: 'Cancel work' }));
  const dialog = within(await screen.findByRole('dialog'));
  expect(dialog.getByText(/agent:kit/)).toBeVisible();
  fireEvent.click(dialog.getByRole('button', { name: 'Confirm cancel' }));
  await waitFor(() =>
    expect(work.cancelWork).toHaveBeenCalledWith(
      expect.objectContaining({
        taskId,
        expectedRevision: 9007199254740993n,
        fencingToken: 9n,
      }),
    ),
  );
});

it('shows claimed reservation and releases it when the lease expires during a stalled refresh', async () => {
  vi.useFakeTimers({ shouldAdvanceTime: true });
  workRefresh.intervalMs = 1_000;
  const expiresAtMs = BigInt(Date.now() + 5_000);
  const snapshot = workSnapshot({
    status: 'claimed',
    claimExpiresAtMs: expiresAtMs,
    offerBudget: 9007199254740994n,
    claimBudget: 9007199254740993n,
    fencingToken: 9n,
    holderId: 'agent:kit',
  });
  const work = mockWork({
    getWork: vi
      .fn<WorkClient['getWork']>()
      .mockResolvedValueOnce(snapshot)
      .mockImplementation(() => new Promise<WorkSnapshot>(() => {})),
  });
  await viewWork(work);
  await act(async () => {
    await vi.advanceTimersByTimeAsync(1_050);
  });
  expect(work.getWork).toHaveBeenCalledTimes(2);
  expect(screen.getByText('claimed')).toBeVisible();
  expect(screen.getByText('9007199254740993')).toBeVisible();
  expect(screen.getByText('Reserved against Agent capacity')).toBeVisible();

  await act(async () => {
    await vi.advanceTimersByTimeAsync(5_000);
  });
  expect(screen.getByText('claimed')).toBeVisible();
  expect(screen.getByText('Observed lease expired. Refresh to check for renewal.')).toBeVisible();
  expect(screen.getByText('Lease expired')).toBeVisible();
  expect(screen.queryByText('Reserved against Agent capacity')).toBeNull();
});

it('restores reservation display after a renewed claim deadline', async () => {
  let claimExpiresAtMs = BigInt(Date.now() - 1_000);
  let claimBudget = 3n;
  const work = mockWork({
    getWork: vi.fn(async () =>
      workSnapshot({
        status: 'claimed',
        claimExpiresAtMs,
        claimBudget,
        fencingToken: 9n,
        holderId: 'agent:kit',
      }),
    ),
  });
  await viewWork(work);
  expect(screen.getByText('claimed')).toBeVisible();
  expect(screen.getByText('Observed lease expired. Refresh to check for renewal.')).toBeVisible();
  expect(screen.getByText('3')).toBeVisible();

  claimExpiresAtMs = BigInt(Date.now() + 60_000);
  claimBudget = 4n;
  fireEvent.click(screen.getByRole('button', { name: 'Refresh work' }));
  expect(await screen.findByText('Reserved against Agent capacity')).toBeVisible();
  expect(screen.getByText('4')).toBeVisible();
  expect(screen.queryByText('Observed lease expired. Refresh to check for renewal.')).toBeNull();
  expect(screen.getByText('Lease expires')).toBeVisible();
});

it('opens a job from structured steps and panels without raw JSON input', async () => {
  const jobs = mockJobs({
    openJob: vi
      .fn()
      .mockRejectedValueOnce(new ConnectError('temporary', Code.Unavailable))
      .mockResolvedValueOnce(jobSnapshot()),
    getJob: vi.fn(async () =>
      jobSnapshot({
        status: 'missing',
        revision: 0n,
        plan: { requestId: '', steps: [], panels: [] },
        steps: [],
        panels: [],
      }),
    ),
  });
  render(page({ jobs }));
  fireEvent.change(screen.getByLabelText('Job ID'), { target: { value: jobId } });
  fireEvent.change(screen.getByLabelText('Step ID'), { target: { value: 'verify' } });
  fireEvent.change(screen.getByLabelText('Assignee agent ID'), { target: { value: 'agent:kit' } });
  fireEvent.click(screen.getByRole('button', { name: 'Add step' }));
  fireEvent.change(screen.getByLabelText('Panel ID'), { target: { value: 'review' } });
  fireEvent.change(screen.getByLabelText('Required reviewers'), {
    target: { value: 'agent:ada, agent:sol' },
  });
  fireEvent.change(screen.getByLabelText('Quorum'), { target: { value: '2' } });
  fireEvent.click(screen.getByRole('button', { name: 'Add panel' }));
  expect(screen.queryByRole('textbox', { name: /json/i })).toBeNull();
  fireEvent.click(screen.getByRole('button', { name: 'Open job' }));
  expect(await screen.findByRole('alert')).toHaveTextContent('unavailable');
  fireEvent.click(screen.getByRole('button', { name: 'Open job' }));
  await waitFor(() => expect(jobs.openJob).toHaveBeenCalledTimes(2));
  const first = vi.mocked(jobs.openJob).mock.calls[0][0];
  const second = vi.mocked(jobs.openJob).mock.calls[1][0];
  expect(first).toMatchObject({
    project: projectId,
    teamId,
    jobId,
    plan: {
      steps: [{ stepId: 'verify', assigneeAgentId: 'agent:kit', dependsOn: [] }],
      panels: [
        {
          panelId: 'review',
          requiredReviewerIds: ['agent:ada', 'agent:sol'],
          quorum: 2,
          dependsOn: [],
        },
      ],
    },
  });
  expect(first.plan.requestId).toMatch(/^[0-9a-f-]{36}$/);
  expect(second.plan.requestId).toBe(first.plan.requestId);
});

it('opens a job with step and panel dependency edges from existing IDs', async () => {
  const jobs = mockJobs({
    openJob: vi.fn(async (input) =>
      jobSnapshot({
        plan: input.plan,
        steps: input.plan.steps.map((step: JobStepDef) => ({
          stepId: step.stepId,
          assigneeAgentId: step.assigneeAgentId,
          status: 'pending',
          resultId: '',
          evidenceRef: '',
        })),
        panels: input.plan.panels.map((panel: JobPanelDef) => ({
          panelId: panel.panelId,
          requiredReviewerIds: panel.requiredReviewerIds,
          quorum: panel.quorum,
          status: 'pending',
          reviews: [],
        })),
      }),
    ),
    getJob: vi.fn(async () =>
      jobSnapshot({
        status: 'missing',
        revision: 0n,
        plan: { requestId: '', steps: [], panels: [] },
        steps: [],
        panels: [],
      }),
    ),
  });
  render(page({ jobs }));
  fireEvent.change(screen.getByLabelText('Job ID'), { target: { value: jobId } });
  fireEvent.change(screen.getByLabelText('Step ID'), { target: { value: 'verify' } });
  fireEvent.change(screen.getByLabelText('Assignee agent ID'), { target: { value: 'agent:kit' } });
  fireEvent.click(screen.getByRole('button', { name: 'Add step' }));
  fireEvent.change(screen.getByLabelText('Step ID'), { target: { value: 'ship' } });
  fireEvent.change(screen.getByLabelText('Assignee agent ID'), { target: { value: 'agent:remy' } });
  fireEvent.click(screen.getByRole('button', { name: 'Add step' }));
  const plannedSteps = screen.getByRole('list', { name: 'Planned steps' });
  const ship = within(plannedSteps).getByText('ship').closest('li');
  expect(ship).toBeTruthy();
  fireEvent.change(within(ship!).getByLabelText('Prerequisites for ship prerequisite'), {
    target: { value: 'step:verify' },
  });
  fireEvent.click(within(ship!).getByRole('button', { name: 'Add prerequisite' }));
  expect(within(ship!).getByRole('button', { name: 'Remove step:verify' })).toBeVisible();
  fireEvent.change(screen.getByLabelText('Panel ID'), { target: { value: 'review' } });
  fireEvent.change(screen.getByLabelText('Required reviewers'), {
    target: { value: 'agent:ada, agent:sol' },
  });
  fireEvent.change(screen.getByLabelText('Quorum'), { target: { value: '2' } });
  fireEvent.click(screen.getByRole('button', { name: 'Add panel' }));
  const plannedPanels = screen.getByRole('list', { name: 'Planned panels' });
  const review = within(plannedPanels).getByText('review').closest('li');
  expect(review).toBeTruthy();
  fireEvent.change(within(review!).getByLabelText('Prerequisites for review prerequisite'), {
    target: { value: 'step:ship' },
  });
  fireEvent.click(within(review!).getByRole('button', { name: 'Add prerequisite' }));
  fireEvent.change(within(review!).getByLabelText('Prerequisites for review prerequisite'), {
    target: { value: 'step:verify' },
  });
  fireEvent.click(within(review!).getByRole('button', { name: 'Add prerequisite' }));
  expect(within(review!).queryByRole('option', { name: 'panel:review' })).toBeNull();
  const verify = within(plannedSteps).getByText('verify').closest('li')!;
  expect(within(verify).queryByRole('option', { name: 'step:ship' })).toBeNull();
  expect(within(verify).queryByRole('option', { name: 'panel:review' })).toBeNull();
  expect(screen.queryByRole('textbox', { name: /json/i })).toBeNull();
  fireEvent.click(screen.getByRole('button', { name: 'Open job' }));
  await waitFor(() => expect(jobs.openJob).toHaveBeenCalledTimes(1));
  expect(vi.mocked(jobs.openJob).mock.calls[0][0].plan).toMatchObject({
    steps: [
      { stepId: 'verify', assigneeAgentId: 'agent:kit', dependsOn: [] },
      { stepId: 'ship', assigneeAgentId: 'agent:remy', dependsOn: [{ kind: 'step', stepId: 'verify' }] },
    ],
    panels: [
      {
        panelId: 'review',
        requiredReviewerIds: ['agent:ada', 'agent:sol'],
        quorum: 2,
        dependsOn: [
          { kind: 'step', stepId: 'ship' },
          { kind: 'step', stepId: 'verify' },
        ],
      },
    ],
  });
});

it('drops dangling dependency edges when a prerequisite step is removed', async () => {
  const jobs = mockJobs({
    openJob: vi.fn(async (input) =>
      jobSnapshot({
        plan: input.plan,
        steps: input.plan.steps.map((step: JobStepDef) => ({
          stepId: step.stepId,
          assigneeAgentId: step.assigneeAgentId,
          status: 'pending',
          resultId: '',
          evidenceRef: '',
        })),
        panels: input.plan.panels.map((panel: JobPanelDef) => ({
          panelId: panel.panelId,
          requiredReviewerIds: panel.requiredReviewerIds,
          quorum: panel.quorum,
          status: 'pending',
          reviews: [],
        })),
      }),
    ),
    getJob: vi.fn(async () =>
      jobSnapshot({
        status: 'missing',
        revision: 0n,
        plan: { requestId: '', steps: [], panels: [] },
        steps: [],
        panels: [],
      }),
    ),
  });
  render(page({ jobs }));
  fireEvent.change(screen.getByLabelText('Job ID'), { target: { value: jobId } });
  fireEvent.change(screen.getByLabelText('Step ID'), { target: { value: 'verify' } });
  fireEvent.change(screen.getByLabelText('Assignee agent ID'), { target: { value: 'agent:kit' } });
  fireEvent.click(screen.getByRole('button', { name: 'Add step' }));
  fireEvent.change(screen.getByLabelText('Panel ID'), { target: { value: 'review' } });
  fireEvent.change(screen.getByLabelText('Required reviewers'), {
    target: { value: 'agent:ada' },
  });
  fireEvent.click(screen.getByRole('button', { name: 'Add panel' }));
  const plannedPanels = screen.getByRole('list', { name: 'Planned panels' });
  const review = within(plannedPanels).getByText('review').closest('li');
  expect(review).toBeTruthy();
  fireEvent.click(within(review!).getByRole('button', { name: 'Add prerequisite' }));
  expect(within(review!).getByRole('button', { name: 'Remove step:verify' })).toBeVisible();
  fireEvent.click(screen.getByRole('button', { name: 'Remove step' }));
  expect(screen.queryByRole('list', { name: 'Planned steps' })).toBeNull();
  expect(
    within(screen.getByRole('list', { name: 'Planned panels' })).queryByRole('button', { name: 'Remove step:verify' }),
  ).toBeNull();
  expect(within(screen.getByRole('list', { name: 'Planned panels' })).getByText('No prerequisites.')).toBeVisible();
  fireEvent.click(screen.getByRole('button', { name: 'Open job' }));
  await waitFor(() => expect(jobs.openJob).toHaveBeenCalledTimes(1));
  expect(vi.mocked(jobs.openJob).mock.calls[0][0].plan).toMatchObject({
    steps: [],
    panels: [{ panelId: 'review', dependsOn: [] }],
  });
});

it('shows job step and panel progress for the selected team', async () => {
  const jobs = mockJobs({
    getJob: vi.fn(async () =>
      jobSnapshot({
        steps: [
          {
            stepId: 'verify',
            assigneeAgentId: 'agent:kit',
            status: 'completed',
            resultId: 'result-1',
            evidenceRef: 'ev-9',
          },
        ],
        panels: [
          {
            panelId: 'review',
            requiredReviewerIds: ['agent:ada', 'agent:sol'],
            quorum: 2,
            status: 'active',
            reviews: [{ reviewerId: 'agent:ada', reviewId: 'rev-1', evidenceRef: 'ev-ada' }],
          },
        ],
      }),
    ),
  });
  await viewJob(jobs);
  const steps = screen.getByRole('list', { name: 'Job steps' });
  expect(within(steps).getByText('completed')).toBeVisible();
  expect(within(steps).getByText(/result-1/)).toBeVisible();
  const panels = screen.getByRole('list', { name: 'Review panels' });
  expect(within(panels).getByText('active')).toBeVisible();
  expect(within(panels).getByText(/ev-ada/)).toBeVisible();
  expect(within(panels).getByText('1 of 2 reviews received. Awaiting agent:sol')).toBeVisible();
  expect(within(panels).getByRole('list', { name: 'Reviews for review' })).toHaveTextContent('agent:ada');
});

it('does not cancel the next revision of a job during confirmation', async () => {
  const queries = new QueryClient();
  const jobs = mockJobs();
  render(
    <QueryClientProvider client={queries}>
      <TeamWorkPanel
        project={projectId}
        teamId={teamId}
        admin
        work={mockWork()}
        jobs={jobs}
        onUnauthenticated={vi.fn()}
      />
    </QueryClientProvider>,
  );
  fireEvent.change(screen.getByLabelText('Job ID'), { target: { value: jobId } });
  fireEvent.click(screen.getByRole('button', { name: 'View job' }));
  fireEvent.click(await screen.findByRole('button', { name: 'Cancel job' }));
  const dialog = within(await screen.findByRole('dialog'));
  act(() => {
    queries.setQueryData(['team-job', projectId, teamId, jobId], jobSnapshot({ revision: 8n }));
  });
  expect(await dialog.findByRole('alert')).toHaveTextContent(/changed/);
  expect(dialog.getByRole('button', { name: 'Confirm cancel' })).toBeDisabled();
  expect(jobs.cancelJob).not.toHaveBeenCalled();
});

it('cancels an open job with the observed revision after confirmation', async () => {
  const jobs = mockJobs();
  await viewJob(jobs);
  fireEvent.click(screen.getByRole('button', { name: 'Cancel job' }));
  const dialog = within(await screen.findByRole('dialog'));
  fireEvent.click(dialog.getByRole('button', { name: 'Confirm cancel' }));
  await waitFor(() =>
    expect(jobs.cancelJob).toHaveBeenCalledWith(expect.objectContaining({ jobId, expectedRevision: 7n })),
  );
});

it('shows a completed job’s final step and review evidence without a cancel control', async () => {
  const jobs = mockJobs({
    getJob: vi.fn(async () =>
      jobSnapshot({
        status: 'completed',
        revision: 9n,
        steps: [
          {
            stepId: 'verify',
            assigneeAgentId: 'agent:kit',
            status: 'completed',
            resultId: 'result-done',
            evidenceRef: 'ev-done',
          },
        ],
        panels: [
          {
            panelId: 'review',
            requiredReviewerIds: ['agent:ada', 'agent:sol'],
            quorum: 2,
            status: 'satisfied',
            reviews: [
              { reviewerId: 'agent:ada', reviewId: 'rev-ada', evidenceRef: 'ev-ada' },
              { reviewerId: 'agent:sol', reviewId: 'rev-sol', evidenceRef: 'ev-sol' },
            ],
          },
        ],
      }),
    ),
  });
  await viewJob(jobs);
  expect(screen.getByText('rev 9')).toBeVisible();
  expect(screen.getAllByText('completed').length).toBeGreaterThanOrEqual(2);
  const steps = screen.getByRole('list', { name: 'Job steps' });
  expect(within(steps).getByText('completed')).toBeVisible();
  expect(within(steps).getByText(/result-done/)).toBeVisible();
  expect(within(steps).getByText(/ev-done/)).toBeVisible();
  const panels = screen.getByRole('list', { name: 'Review panels' });
  expect(within(panels).getByText('satisfied')).toBeVisible();
  expect(within(panels).getByText('ev-ada')).toBeVisible();
  expect(within(panels).getByText('ev-sol')).toBeVisible();
  expect(within(panels).queryByText(/Awaiting/)).toBeNull();
  expect(screen.queryByRole('button', { name: 'Cancel job' })).toBeNull();
});
it('does not leak work across team selection changes', async () => {
  let release!: (value: WorkSnapshot) => void;
  const pending = new Promise<WorkSnapshot>((resolve) => {
    release = resolve;
  });
  const work = mockWork({
    getWork: vi.fn(async (input) => {
      if (input.teamId === 'team-a') return pending;
      return workSnapshot({
        taskId,
        offerId: 'offer-b',
        correlationId: 'team-b-only',
        status: 'offered',
      });
    }),
  });
  const queries = new QueryClient();
  const view = render(
    <QueryClientProvider client={queries}>
      <TeamWorkPanel
        project={projectId}
        teamId="team-a"
        admin
        work={work}
        jobs={mockJobs()}
        onUnauthenticated={vi.fn()}
      />
    </QueryClientProvider>,
  );
  fireEvent.change(screen.getByLabelText('Task ID'), { target: { value: taskId } });
  fireEvent.click(screen.getByRole('button', { name: 'View work' }));
  expect(await screen.findByText('Loading work…')).toBeVisible();
  view.rerender(
    <QueryClientProvider client={queries}>
      <TeamWorkPanel
        project={projectId}
        teamId="team-b"
        admin
        work={work}
        jobs={mockJobs()}
        onUnauthenticated={vi.fn()}
      />
    </QueryClientProvider>,
  );
  fireEvent.change(screen.getByLabelText('Task ID'), { target: { value: taskId } });
  fireEvent.click(screen.getByRole('button', { name: 'View work' }));
  expect(await screen.findByText('team-b-only')).toBeVisible();
  await act(async () => {
    release(workSnapshot({ offerId: 'offer-a', correlationId: 'team-a-stale' }));
  });
  expect(screen.queryByText('team-a-stale')).toBeNull();
  expect(screen.getByText('team-b-only')).toBeVisible();
});

it('clears work content immediately when authentication fails', async () => {
  const signedOut = vi.fn();
  const work = mockWork({
    getWork: vi.fn(async () => {
      throw new ConnectError('Sign in again.', Code.Unauthenticated);
    }),
  });
  render(page({ work, onUnauthenticated: signedOut }));
  fireEvent.change(screen.getByLabelText('Task ID'), { target: { value: taskId } });
  fireEvent.click(screen.getByRole('button', { name: 'View work' }));
  await waitFor(() => expect(signedOut).toHaveBeenCalledOnce());
  expect(screen.queryByText('offer-1')).toBeNull();
  expect(screen.queryByRole('button', { name: 'Cancel work' })).toBeNull();
});

it('clears job content when a cancel is denied', async () => {
  const jobs = mockJobs({
    cancelJob: vi.fn(async () => {
      throw new ConnectError('denied', Code.PermissionDenied);
    }),
  });
  await viewJob(jobs);
  fireEvent.click(screen.getByRole('button', { name: 'Cancel job' }));
  const dialog = within(await screen.findByRole('dialog'));
  fireEvent.click(dialog.getByRole('button', { name: 'Confirm cancel' }));
  expect(await screen.findByRole('alert')).toHaveTextContent('do not have access');
  expect(screen.queryByRole('list', { name: 'Job steps' })).toBeNull();
  expect(screen.queryByText(/rev /)).toBeNull();
  expect(screen.queryByRole('button', { name: 'Cancel job' })).toBeNull();
});

it('invalidates only this team’s work and job queries when cancel is denied', async () => {
  const queries = new QueryClient();
  const otherJobKey = ['team-job', projectId, 'other-team', 'other-job'] as const;
  const otherWorkKey = ['team-work', projectId, 'other-team', taskId] as const;
  queries.setQueryData(otherJobKey, jobSnapshot({ jobId: 'other-job' }));
  queries.setQueryData(otherWorkKey, workSnapshot());
  const jobs = mockJobs({
    cancelJob: vi.fn(async () => {
      throw new ConnectError('denied', Code.PermissionDenied);
    }),
  });
  render(
    <QueryClientProvider client={queries}>
      <TeamWorkPanel
        project={projectId}
        teamId={teamId}
        admin
        work={mockWork()}
        jobs={jobs}
        onUnauthenticated={vi.fn()}
      />
    </QueryClientProvider>,
  );
  fireEvent.change(screen.getByLabelText('Job ID'), { target: { value: jobId } });
  fireEvent.click(screen.getByRole('button', { name: 'View job' }));
  await screen.findByRole('list', { name: 'Job steps' });
  expect(queries.getQueryCache().findAll({ queryKey: ['team-job', projectId, teamId] }).length).toBeGreaterThan(0);
  fireEvent.click(screen.getByRole('button', { name: 'Cancel job' }));
  const dialog = within(await screen.findByRole('dialog'));
  fireEvent.click(dialog.getByRole('button', { name: 'Confirm cancel' }));
  expect(await screen.findByRole('alert')).toHaveTextContent('do not have access');
  await waitFor(() => {
    expect(queries.getQueryCache().findAll({ queryKey: ['team-job', projectId, teamId] })).toHaveLength(0);
    expect(queries.getQueryCache().findAll({ queryKey: ['team-work', projectId, teamId] })).toHaveLength(0);
  });
  expect(queries.getQueryData(otherJobKey)).toEqual(jobSnapshot({ jobId: 'other-job' }));
  expect(queries.getQueryData(otherWorkKey)).toEqual(workSnapshot());
});

it('reuses the original open request id after a lost response and refresh', async () => {
  const jobs = mockJobs({
    openJob: vi
      .fn()
      .mockRejectedValueOnce(new ConnectError('offline', Code.Unavailable))
      .mockResolvedValueOnce(jobSnapshot({ revision: 1n })),
    getJob: vi.fn(async () => jobSnapshot({ revision: 2n })),
  });
  render(page({ jobs }));
  fireEvent.change(screen.getByLabelText('Job ID'), { target: { value: jobId } });
  fireEvent.change(screen.getByLabelText('Step ID'), { target: { value: 'verify' } });
  fireEvent.change(screen.getByLabelText('Assignee agent ID'), { target: { value: 'agent:kit' } });
  fireEvent.click(screen.getByRole('button', { name: 'Add step' }));
  fireEvent.click(screen.getByRole('button', { name: 'Open job' }));
  await screen.findByRole('alert');
  fireEvent.click(screen.getByRole('button', { name: 'View job' }));
  await screen.findByText('rev 2');
  fireEvent.click(screen.getByRole('button', { name: 'Open job' }));
  await waitFor(() => expect(jobs.openJob).toHaveBeenCalledTimes(2));
  const calls = vi.mocked(jobs.openJob).mock.calls;
  expect(calls[1][0].plan.requestId).toBe(calls[0][0].plan.requestId);
});

it('requires a reachable quorum with distinct reviewers', () => {
  render(page());
  fireEvent.change(screen.getByLabelText('Panel ID'), { target: { value: 'review' } });
  fireEvent.change(screen.getByLabelText('Required reviewers'), { target: { value: 'remy, remy' } });
  const add = screen.getByRole('button', { name: 'Add panel' });
  expect(add).toBeDisabled();
  fireEvent.change(screen.getByLabelText('Required reviewers'), { target: { value: 'remy, quinn' } });
  for (const value of ['3', '1.5', '2abc']) {
    fireEvent.change(screen.getByLabelText('Quorum'), { target: { value } });
    expect(add).toBeDisabled();
  }
  fireEvent.change(screen.getByLabelText('Quorum'), { target: { value: '2' } });
  expect(add).toBeEnabled();
});
