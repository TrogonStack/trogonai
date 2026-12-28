import { Code, ConnectError, createClient } from '@connectrpc/connect';
import { teamWork } from '@trogonai/proto';

import { opaqueId } from './activity-client';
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
  claimExpiresAtMs: bigint;
  claimBudget: bigint;
  fencingToken: bigint;
  holderId: string;
  resultId: string;
  resultCorrelationId: string;
  resultEvidenceRef: string;
  privateRecipientAgentId: string;
};

export type WorkRef = {
  project: string;
  teamId: string;
  taskId: string;
};

type OfferWorkInput = WorkRef & {
  offerId: string;
  roleId: string;
  correlationId: string;
  evidenceRef: string;
  requiredCapabilities?: string[];
  budget?: bigint;
  signal?: AbortSignal;
};

export type WorkClient = {
  offerWork(input: OfferWorkInput): Promise<WorkSnapshot>;
  offerPrivateWork(input: OfferWorkInput & { recipientAgentId: string }): Promise<WorkSnapshot>;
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

function offerFields(input: OfferWorkInput) {
  const { offerId, roleId, correlationId, evidenceRef, requiredCapabilities, budget } = input;
  return {
    ...scope(input),
    offerId,
    roleId,
    correlationId,
    evidenceRef,
    requiredCapabilities,
    budget,
  };
}

function snapshot(reply: teamWork.WorkView | undefined, taskId: string): WorkSnapshot {
  if (
    !reply ||
    reply.taskId !== taskId ||
    !reply.revision ||
    !statuses.has(reply.status) ||
    !reply.offerId ||
    !reply.roleId ||
    (reply.status !== 'cancelled' && (!reply.correlationId || !reply.evidenceRef)) ||
    (reply.status === 'claimed' &&
      (!reply.holderId ||
        !reply.fencingToken ||
        !reply.claimExpiresAtMs ||
        reply.claimExpiresAtMs > 8640000000000000n ||
        reply.claimBudget > reply.offerBudget)) ||
    (reply.status !== 'claimed' && (reply.claimExpiresAtMs || reply.claimBudget)) ||
    (reply.status === 'completed' && (!reply.resultId || !reply.resultEvidenceRef || !reply.resultCorrelationId)) ||
    (reply.privateRecipientAgentId &&
      (!opaqueId(reply.privateRecipientAgentId) ||
        (reply.holderId && reply.holderId !== reply.privateRecipientAgentId))) ||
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
    claimExpiresAtMs: reply.claimExpiresAtMs,
    claimBudget: reply.claimBudget,
    fencingToken: reply.fencingToken,
    holderId: reply.holderId,
    resultId: reply.resultId,
    resultCorrelationId: reply.resultCorrelationId,
    resultEvidenceRef: reply.resultEvidenceRef,
    privateRecipientAgentId: reply.privateRecipientAgentId,
  };
}

function offered(work: WorkSnapshot, input: OfferWorkInput) {
  if (work.offerId !== input.offerId || work.roleId !== input.roleId) invalid();
  return work;
}

export function workClient(tag: string): WorkClient {
  const client = createClient(teamWork.TeamWorkService, teamTransport(tag));
  return {
    async offerWork(input) {
      const reply = await client.offerWork(offerFields(input), { signal: input.signal });
      const work = offered(snapshot(reply.work, input.taskId), input);
      if (work.privateRecipientAgentId) invalid();
      return work;
    },
    async offerPrivateWork(input) {
      const { recipientAgentId } = input;
      if (!opaqueId(recipientAgentId)) invalid();
      const reply = await client.offerPrivateWork(
        { offer: offerFields(input), recipientAgentId },
        { signal: input.signal },
      );
      const work = offered(snapshot(reply.work, input.taskId), input);
      if (work.privateRecipientAgentId !== recipientAgentId) invalid();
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
