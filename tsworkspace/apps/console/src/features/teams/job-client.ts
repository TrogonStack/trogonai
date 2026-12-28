import { create, equals } from '@bufbuild/protobuf';
import { Code, ConnectError, createClient } from '@connectrpc/connect';
import { teamJob } from '@trogonai/proto';

import { teamTransport } from './team-transport';

const statuses = new Set(['missing', 'open', 'completed', 'cancelled']);
const stepStatuses = new Set(['pending', 'active', 'completed']);
const panelStatuses = new Set(['pending', 'active', 'satisfied']);

export type JobDependency = { kind: 'step'; stepId: string } | { kind: 'panel'; panelId: string };

export type JobStepDef = {
  stepId: string;
  assigneeAgentId: string;
  dependsOn: JobDependency[];
};

export type JobPanelDef = {
  panelId: string;
  requiredReviewerIds: string[];
  quorum: number;
  dependsOn: JobDependency[];
};

export type JobPlan = {
  requestId: string;
  steps: JobStepDef[];
  panels: JobPanelDef[];
};

export type JobStep = {
  stepId: string;
  assigneeAgentId: string;
  status: string;
  resultId: string;
  evidenceRef: string;
};

export type JobReview = {
  reviewerId: string;
  reviewId: string;
  evidenceRef: string;
};

export type JobPanel = {
  panelId: string;
  requiredReviewerIds: string[];
  quorum: number;
  status: string;
  reviews: JobReview[];
};

export type JobSnapshot = {
  jobId: string;
  revision: bigint;
  status: string;
  plan: JobPlan;
  steps: JobStep[];
  panels: JobPanel[];
};

export type JobRef = {
  project: string;
  teamId: string;
  jobId: string;
};

export type JobClient = {
  openJob(input: JobRef & { plan: JobPlan; signal?: AbortSignal }): Promise<JobSnapshot>;
  getJob(input: JobRef & { signal?: AbortSignal }): Promise<JobSnapshot>;
  cancelJob(
    input: JobRef & {
      expectedRevision: bigint;
      signal?: AbortSignal;
    },
  ): Promise<JobSnapshot>;
};

function invalid(): never {
  throw new ConnectError('Invalid job response.', Code.DataLoss);
}

function scope(input: JobRef) {
  return { projectId: { value: input.project }, teamId: { value: input.teamId }, jobId: input.jobId };
}

function dependency(value: teamJob.JobDependency): JobDependency {
  if (value.target.case === 'stepId' && value.target.value) return { kind: 'step', stepId: value.target.value };
  if (value.target.case === 'panelId' && value.target.value) return { kind: 'panel', panelId: value.target.value };
  invalid();
}

function planDependency(value: JobDependency): teamJob.JobDependency['target'] {
  if (value.kind === 'step') return { case: 'stepId', value: value.stepId };
  return { case: 'panelId', value: value.panelId };
}

function plan(value: teamJob.JobPlan | undefined): JobPlan {
  if (!value?.requestId) invalid();
  const stepIds = new Set<string>();
  const panelIds = new Set<string>();
  const steps = value.steps.map(({ stepId, assigneeAgentId, dependsOn }) => {
    if (!stepId || stepIds.has(stepId) || !assigneeAgentId) invalid();
    stepIds.add(stepId);
    return { stepId, assigneeAgentId, dependsOn: dependsOn.map(dependency) };
  });
  const panels = value.panels.map(({ panelId, requiredReviewerIds, quorum, dependsOn }) => {
    if (
      !panelId ||
      panelIds.has(panelId) ||
      !quorum ||
      quorum > requiredReviewerIds.length ||
      new Set(requiredReviewerIds).size !== requiredReviewerIds.length ||
      requiredReviewerIds.some((id) => !id)
    )
      invalid();
    panelIds.add(panelId);
    return { panelId, requiredReviewerIds, quorum, dependsOn: dependsOn.map(dependency) };
  });
  if (!steps.length && !panels.length) invalid();
  return { requestId: value.requestId, steps, panels };
}

function snapshot(reply: teamJob.JobView | undefined, jobId: string): JobSnapshot {
  if (!reply || reply.jobId !== jobId || !reply.revision || !statuses.has(reply.status)) invalid();
  const next = plan(reply.plan);
  const assignments = new Map(next.steps.map((step) => [step.stepId, step.assigneeAgentId]));
  const panelsById = new Map(next.panels.map((panel) => [panel.panelId, panel]));
  if (reply.steps.length !== assignments.size || reply.panels.length !== panelsById.size) invalid();
  const steps = reply.steps.map(({ stepId, assigneeAgentId, status, resultId, evidenceRef }) => {
    if (
      assignments.get(stepId) !== assigneeAgentId ||
      !stepStatuses.has(status) ||
      (status === 'completed' ? !resultId || !evidenceRef : resultId || evidenceRef)
    )
      invalid();
    return { stepId, assigneeAgentId, status, resultId, evidenceRef };
  });
  const panels = reply.panels.map(({ panelId, requiredReviewerIds, quorum, status, reviews }) => {
    const definition = panelsById.get(panelId);
    if (
      !definition ||
      definition.quorum !== quorum ||
      definition.requiredReviewerIds.length !== requiredReviewerIds.length ||
      requiredReviewerIds.some((id) => !definition.requiredReviewerIds.includes(id)) ||
      (status === 'satisfied') !== reviews.length >= quorum ||
      (status === 'pending' && reviews.length > 0) ||
      !panelStatuses.has(status) ||
      quorum > requiredReviewerIds.length ||
      new Set(requiredReviewerIds).size !== requiredReviewerIds.length ||
      requiredReviewerIds.some((id) => !id)
    )
      invalid();
    const seen = new Set<string>();
    const reviewers = new Set(requiredReviewerIds);
    return {
      panelId,
      requiredReviewerIds,
      quorum,
      status,
      reviews: reviews.map(({ reviewerId, reviewId, evidenceRef }) => {
        if (!reviewers.delete(reviewerId) || !reviewId || seen.has(reviewId) || !evidenceRef) invalid();
        seen.add(reviewId);
        return { reviewerId, reviewId, evidenceRef };
      }),
    };
  });
  if (new Set(steps.map((step) => step.stepId)).size !== steps.length) invalid();
  if (new Set(panels.map((panel) => panel.panelId)).size !== panels.length) invalid();
  if (
    reply.status === 'completed' &&
    (steps.some((step) => step.status !== 'completed') || panels.some((panel) => panel.status !== 'satisfied'))
  )
    invalid();
  return { jobId: reply.jobId, revision: reply.revision, status: reply.status, plan: next, steps, panels };
}

export function jobClient(tag: string): JobClient {
  const client = createClient(teamJob.TeamJobService, teamTransport(tag));
  return {
    async openJob(input) {
      const requested = create(teamJob.JobPlanSchema, {
        requestId: input.plan.requestId,
        steps: input.plan.steps.map(({ stepId, assigneeAgentId, dependsOn }) => ({
          stepId,
          assigneeAgentId,
          dependsOn: dependsOn.map((item) => ({ target: planDependency(item) })),
        })),
        panels: input.plan.panels.map(({ panelId, requiredReviewerIds, quorum, dependsOn }) => ({
          panelId,
          requiredReviewerIds,
          quorum,
          dependsOn: dependsOn.map((item) => ({ target: planDependency(item) })),
        })),
      });
      const reply = await client.openJob({ ...scope(input), plan: requested }, { signal: input.signal });
      const job = snapshot(reply.job, input.jobId);
      if (
        (job.status !== 'open' && job.status !== 'completed') ||
        !reply.job?.plan ||
        !equals(teamJob.JobPlanSchema, requested, reply.job.plan)
      )
        invalid();
      return job;
    },
    async getJob(input) {
      const reply = await client.getJob(scope(input), { signal: input.signal });
      return snapshot(reply.job, input.jobId);
    },
    async cancelJob(input) {
      const reply = await client.cancelJob(
        { ...scope(input), expectedRevision: input.expectedRevision },
        { signal: input.signal },
      );
      const job = snapshot(reply.job, input.jobId);
      if (job.status !== 'cancelled' || job.revision !== input.expectedRevision + 1n) invalid();
      return job;
    },
  };
}
