import { create, fromBinary, toBinary } from '@bufbuild/protobuf';
import { Code } from '@connectrpc/connect';
import { teamJob as wire } from '@trogonai/proto';
import { afterEach, expect, it, vi } from 'vitest';

import { jobClient } from './job-client';

const input = { project: 'shop', teamId: 'checkout', jobId: 'ship-feature' };
const scope = { projectId: { value: 'shop' }, teamId: { value: 'checkout' }, jobId: 'ship-feature' };
const service = window.location.origin + '/trogonai.teams.v1alpha1.TeamJobService/';
const plan = {
  requestId: 'req-1',
  steps: [{ stepId: 'implement', assigneeAgentId: 'agent:remy', dependsOn: [] }],
  panels: [
    {
      panelId: 'review',
      requiredReviewerIds: ['agent:quinn'],
      quorum: 1,
      dependsOn: [{ kind: 'step' as const, stepId: 'implement' }],
    },
  ],
};

function response(bytes: Uint8Array) {
  return new Response(Uint8Array.from(bytes), { headers: { 'content-type': 'application/proto' } });
}

function job(status: string, revision: bigint) {
  return create(wire.JobViewSchema, {
    jobId: input.jobId,
    revision,
    status,
    plan: {
      requestId: plan.requestId,
      steps: plan.steps.map(({ stepId, assigneeAgentId }) => ({ stepId, assigneeAgentId })),
      panels: plan.panels.map(({ panelId, requiredReviewerIds, quorum, dependsOn }) => ({
        panelId,
        requiredReviewerIds,
        quorum,
        dependsOn: dependsOn.map((item) => ({ target: { case: 'stepId' as const, value: item.stepId } })),
      })),
    },
    steps: [{ stepId: 'implement', assigneeAgentId: 'agent:remy', status: 'pending' }],
    panels: [
      {
        panelId: 'review',
        requiredReviewerIds: ['agent:quinn'],
        quorum: 1,
        status: 'pending',
        reviews: [],
      },
    ],
  });
}

function completed(revision: bigint) {
  const view = job('completed', revision);
  view.steps[0].status = 'completed';
  view.steps[0].resultId = 'result-1';
  view.steps[0].evidenceRef = 'ev-result';
  view.panels[0].status = 'satisfied';
  view.panels[0].reviews = [
    create(wire.JobReviewViewSchema, {
      reviewerId: 'agent:quinn',
      reviewId: 'rev-1',
      evidenceRef: 'ev-review',
    }),
  ];
  return view;
}

afterEach(() => vi.unstubAllGlobals());

it('opens, reads and cancels jobs over the signed session without browser authority', async () => {
  const request = vi
    .fn<typeof fetch>()
    .mockResolvedValueOnce(
      response(toBinary(wire.OpenJobResponseSchema, create(wire.OpenJobResponseSchema, { job: job('open', 1n) }))),
    )
    .mockResolvedValueOnce(
      response(toBinary(wire.GetJobResponseSchema, create(wire.GetJobResponseSchema, { job: job('open', 1n) }))),
    )
    .mockResolvedValueOnce(
      response(
        toBinary(wire.CancelJobResponseSchema, create(wire.CancelJobResponseSchema, { job: job('cancelled', 2n) })),
      ),
    )
    .mockResolvedValueOnce(new Response(null, { status: 409, headers: { 'TrogonAI-Session': 'mismatch' } }));
  vi.stubGlobal('fetch', request);
  const client = jobClient('verified');
  await expect(client.openJob({ ...input, plan })).resolves.toMatchObject({
    jobId: input.jobId,
    status: 'open',
    revision: 1n,
  });
  await expect(client.getJob(input)).resolves.toMatchObject({ status: 'open', revision: 1n });
  await expect(client.cancelJob({ ...input, expectedRevision: 1n })).resolves.toMatchObject({
    status: 'cancelled',
    revision: 2n,
  });
  await expect(client.getJob(input)).rejects.toMatchObject({ code: Code.Unauthenticated });
  expect(request.mock.calls.map(([path]) => path)).toEqual([
    service + 'OpenJob',
    service + 'GetJob',
    service + 'CancelJob',
    service + 'GetJob',
  ]);
  for (const [, init] of request.mock.calls) {
    expect(init).toMatchObject({ method: 'POST', credentials: 'same-origin', redirect: 'error', cache: 'no-store' });
    const headers = new Headers(init?.headers);
    expect(headers.get('trogonai-session')).toBe('verified');
    expect(headers.has('authorization')).toBe(false);
  }
  expect(fromBinary(wire.OpenJobRequestSchema, request.mock.calls[0][1]!.body as Uint8Array)).toEqual(
    create(wire.OpenJobRequestSchema, {
      ...scope,
      plan: {
        requestId: plan.requestId,
        steps: [{ stepId: 'implement', assigneeAgentId: 'agent:remy' }],
        panels: [
          {
            panelId: 'review',
            requiredReviewerIds: ['agent:quinn'],
            quorum: 1,
            dependsOn: [{ target: { case: 'stepId', value: 'implement' } }],
          },
        ],
      },
    }),
  );
  expect(fromBinary(wire.CancelJobRequestSchema, request.mock.calls[2][1]!.body as Uint8Array)).toEqual(
    create(wire.CancelJobRequestSchema, { ...scope, expectedRevision: 1n }),
  );
});

it('rejects job replies that drift from the requested job', async () => {
  vi.stubGlobal(
    'fetch',
    vi
      .fn()
      .mockResolvedValueOnce(
        response(
          toBinary(
            wire.GetJobResponseSchema,
            create(wire.GetJobResponseSchema, { job: { ...job('open', 1n), jobId: 'other' } }),
          ),
        ),
      ),
  );
  await expect(jobClient('verified').getJob(input)).rejects.toMatchObject({ code: Code.DataLoss });
});

it('rejects inconsistent assignments and invalid review counts before showing progress', async () => {
  const show = async (view: wire.JobView) => {
    const body = toBinary(wire.GetJobResponseSchema, create(wire.GetJobResponseSchema, { job: view }));
    vi.stubGlobal('fetch', vi.fn().mockResolvedValueOnce(response(body)));
    await expect(jobClient('verified').getJob(input)).rejects.toMatchObject({ code: Code.DataLoss });
  };
  const wrongAgent = job('open', 2n);
  wrongAgent.steps[0].assigneeAgentId = 'other';
  await show(wrongAgent);
  const missingPanel = job('open', 2n);
  missingPanel.panels = [];
  await show(missingPanel);
  const impossible = job('open', 2n);
  impossible.plan!.panels[0].quorum = 2;
  impossible.panels[0].quorum = 2;
  await show(impossible);
  const repeated = job('open', 5n);
  const panel = repeated.panels[0];
  panel.status = 'satisfied';
  panel.requiredReviewerIds = ['agent:quinn', 'agent:remy'];
  repeated.plan!.panels[0].requiredReviewerIds = panel.requiredReviewerIds;
  repeated.plan!.panels[0].quorum = panel.quorum = 2;
  panel.reviews = ['a', 'b'].map((reviewId) =>
    create(wire.JobReviewViewSchema, {
      reviewerId: 'agent:quinn',
      reviewId,
      evidenceRef: 'report',
    }),
  );
  await show(repeated);
  panel.reviews[1].reviewerId = 'other';
  await show(repeated);
});

it('reads a completed job with step and panel evidence over the signed session', async () => {
  vi.stubGlobal(
    'fetch',
    vi
      .fn()
      .mockResolvedValueOnce(
        response(toBinary(wire.GetJobResponseSchema, create(wire.GetJobResponseSchema, { job: completed(4n) }))),
      ),
  );
  await expect(jobClient('verified').getJob(input)).resolves.toMatchObject({
    status: 'completed',
    revision: 4n,
    steps: [{ stepId: 'implement', status: 'completed', resultId: 'result-1', evidenceRef: 'ev-result' }],
    panels: [
      {
        panelId: 'review',
        status: 'satisfied',
        reviews: [{ reviewerId: 'agent:quinn', reviewId: 'rev-1', evidenceRef: 'ev-review' }],
      },
    ],
  });
});

it('rejects completed replies that are missing results, evidence or panel quorum', async () => {
  const show = async (view: wire.JobView) => {
    const body = toBinary(wire.GetJobResponseSchema, create(wire.GetJobResponseSchema, { job: view }));
    vi.stubGlobal('fetch', vi.fn().mockResolvedValueOnce(response(body)));
    await expect(jobClient('verified').getJob(input)).rejects.toMatchObject({ code: Code.DataLoss });
  };
  const pendingStep = completed(5n);
  pendingStep.steps[0].status = 'pending';
  pendingStep.steps[0].resultId = '';
  pendingStep.steps[0].evidenceRef = '';
  await show(pendingStep);
  const missingEvidence = completed(5n);
  missingEvidence.steps[0].evidenceRef = '';
  await show(missingEvidence);
  const unsatisfied = completed(5n);
  unsatisfied.panels[0].status = 'active';
  unsatisfied.panels[0].reviews = [];
  await show(unsatisfied);
  const resultWithoutCompletion = job('open', 5n);
  resultWithoutCompletion.steps[0].resultId = 'result-1';
  resultWithoutCompletion.steps[0].evidenceRef = 'ev-result';
  await show(resultWithoutCompletion);
  resultWithoutCompletion.steps[0].resultId = '';
  await show(resultWithoutCompletion);
});

it('accepts an exact OpenJob retry that returns the completed job', async () => {
  vi.stubGlobal(
    'fetch',
    vi
      .fn()
      .mockResolvedValueOnce(
        response(toBinary(wire.OpenJobResponseSchema, create(wire.OpenJobResponseSchema, { job: completed(4n) }))),
      ),
  );
  await expect(jobClient('verified').openJob({ ...input, plan })).resolves.toMatchObject({
    status: 'completed',
    revision: 4n,
    plan: { requestId: plan.requestId },
    steps: [{ resultId: 'result-1', evidenceRef: 'ev-result' }],
    panels: [{ status: 'satisfied', reviews: [{ evidenceRef: 'ev-review' }] }],
  });
});

it('rejects OpenJob completed replies that drift from the requested plan', async () => {
  const drifted = completed(4n);
  drifted.plan!.requestId = 'other-request';
  vi.stubGlobal(
    'fetch',
    vi
      .fn()
      .mockResolvedValueOnce(
        response(toBinary(wire.OpenJobResponseSchema, create(wire.OpenJobResponseSchema, { job: drifted }))),
      ),
  );
  await expect(jobClient('verified').openJob({ ...input, plan })).rejects.toMatchObject({ code: Code.DataLoss });
});

it('rejects a completed retry with the same request ID and a changed dependency', async () => {
  const drifted = completed(4n);
  drifted.plan!.panels[0].dependsOn = [];
  const body = toBinary(wire.OpenJobResponseSchema, create(wire.OpenJobResponseSchema, { job: drifted }));
  vi.stubGlobal('fetch', vi.fn().mockResolvedValueOnce(response(body)));
  await expect(jobClient('verified').openJob({ ...input, plan })).rejects.toMatchObject({ code: Code.DataLoss });
});
