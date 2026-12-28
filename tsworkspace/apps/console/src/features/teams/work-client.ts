import { Code, ConnectError, createClient } from '@connectrpc/connect';
import { teamWork } from '@trogonai/proto';

import { teamTransport } from './team-transport';

const statuses = new Set(['missing', 'offered', 'claimed', 'completed', 'cancelled']);

export type WorkSnapshot = {
  taskId: string;
  revision: bigint;
  status: string;
  offerId: string;
  roleId: string;
  correlationId: string;
  evidenceRef: string;
  requiredCapabilities: string[];
  offerBudget: bigint;
  fencingToken: bigint;
  holderId: string;
  resultId: string;
  resultCorrelationId: string;
  resultEvidenceRef: string;
};

export type WorkRef = {
  project: string;
  teamId: string;
  taskId: string;
};

export type WorkClient = {
  offerWork(
    input: WorkRef & {
      offerId: string;
      roleId: string;
      correlationId: string;
      evidenceRef: string;
      requiredCapabilities?: string[];
      budget?: bigint;
      signal?: AbortSignal;
    },
  ): Promise<WorkSnapshot>;
  getWork(input: WorkRef & { signal?: AbortSignal }): Promise<WorkSnapshot>;
  cancelWork(
    input: WorkRef & {
      expectedRevision: bigint;
      fencingToken?: bigint;
      signal?: AbortSignal;
    },
  ): Promise<WorkSnapshot>;
};

function invalid(): never {
  throw new ConnectError('Invalid work response.', Code.DataLoss);
}

function scope(input: WorkRef) {
  return { projectId: { value: input.project }, teamId: { value: input.teamId }, taskId: input.taskId };
}

function snapshot(reply: teamWork.WorkView | undefined, taskId: string): WorkSnapshot {
  if (
    !reply ||
    reply.taskId !== taskId ||
    !reply.revision ||
    !statuses.has(reply.status) ||
    (reply.status !== 'missing' && (!reply.offerId || !reply.roleId || !reply.correlationId || !reply.evidenceRef)) ||
    new Set(reply.requiredCapabilities).size !== reply.requiredCapabilities.length ||
    reply.requiredCapabilities.some((capability) => !capability)
  )
    invalid();
  return {
    taskId: reply.taskId,
    revision: reply.revision,
    status: reply.status,
    offerId: reply.offerId,
    roleId: reply.roleId,
    correlationId: reply.correlationId,
    evidenceRef: reply.evidenceRef,
    requiredCapabilities: reply.requiredCapabilities,
    offerBudget: reply.offerBudget,
    fencingToken: reply.fencingToken,
    holderId: reply.holderId,
    resultId: reply.resultId,
    resultCorrelationId: reply.resultCorrelationId,
    resultEvidenceRef: reply.resultEvidenceRef,
  };
}

export function workClient(tag: string): WorkClient {
  const client = createClient(teamWork.TeamWorkService, teamTransport(tag));
  return {
    async offerWork(input) {
      const { offerId, roleId, correlationId, evidenceRef, requiredCapabilities, budget, signal } = input;
      const reply = await client.offerWork(
        {
          ...scope(input),
          offerId,
          roleId,
          correlationId,
          evidenceRef,
          requiredCapabilities,
          budget,
        },
        { signal },
      );
      const work = snapshot(reply.work, input.taskId);
      if (work.status !== 'offered' || work.offerId !== offerId || work.roleId !== roleId) invalid();
      return work;
    },
    async getWork(input) {
      const reply = await client.getWork(scope(input), { signal: input.signal });
      return snapshot(reply.work, input.taskId);
    },
    async cancelWork(input) {
      const reply = await client.cancelWork(
        { ...scope(input), expectedRevision: input.expectedRevision, fencingToken: input.fencingToken },
        { signal: input.signal },
      );
      const work = snapshot(reply.work, input.taskId);
      if (work.status !== 'cancelled' || work.revision !== input.expectedRevision + 1n) invalid();
      return work;
    },
  };
}
