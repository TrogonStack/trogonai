import { isFieldSet } from '@bufbuild/protobuf';
import { Code, ConnectError, createClient } from '@connectrpc/connect';
import { teamCollaboration } from '@trogonai/proto';
import { z } from 'zod';

import { teamTransport } from './team-transport';

export function activityKey(tag: string, project: string, teamId: string, beforeHandoffId?: string) {
  return beforeHandoffId === undefined
    ? (['handoff-activity', tag, project, teamId] as const)
    : (['handoff-activity', tag, project, teamId, beforeHandoffId] as const);
}

export type HandoffRequestedWork = {
  roleId: string;
  budget: bigint;
  requiredCapabilities: string[];
};

const workProgress = z.enum([
  'offered',
  'claimed',
  'lease_expired',
  'completed',
  'cancelled',
  'retries_exhausted',
  'delivery_failed',
]);
export type AutomaticWorkStatus = z.infer<typeof workProgress>;

/** Host-issued automatic Work progress. Absent until the client projects a verified status. */
export const automaticWorkLabels = {
  offered: 'Work offered',
  claimed: 'Work claimed',
  lease_expired: 'Work lease expired',
  completed: 'Work completed',
  cancelled: 'Work cancelled',
  retries_exhausted: 'Work retries exhausted',
  delivery_failed: 'Work delivery failed',
} as const satisfies Record<AutomaticWorkStatus, string>;

export type HandoffEntry = {
  handoffId: string;
  senderAgentId: string;
  recipientAgentId: string;
  status: string;
  replyTo: string;
  revision: bigint;
  timestampMs: bigint;
  requestedWork?: HandoffRequestedWork;
  /** Verified host-issued private Work task ID. Absent unless the host already offered it. */
  automaticTaskId?: string;
  /** Host Work progress for a verified automatic task. Absent on older replies. */
  automaticWorkStatus?: AutomaticWorkStatus;
  /**
   * Host-verified prior managed reply for a cycle review or revision forward.
   * Absent unless the host already linked that reply on this activity page.
   */
  forwardedFrom?: string;
  /**
   * Confirmed automatic ACP reservations for this message, including receipts
   * lost before execution. Paired with turnLimit; both absent on older hosts.
   */
  reservedTurns?: number;
  /** Automatic ACP turn ceiling paired with reservedTurns. */
  turnLimit?: number;
};

const maxRequiredCapabilities = 16;
const automaticTaskIdPattern = /^[0-9a-f]{32}$/;

export function handoffStatusLabel(status: string): string {
  switch (status) {
    case 'awaiting_review':
      return 'Awaiting a second administrator';
    case 'turns_exhausted':
      return 'No automatic turns remaining';
    case 'retirement_ready':
      return 'Ready to retire';
    case 'retired':
      return 'Retired';
    case 'turn_retry_ready':
      return 'Waiting for retry approval';
    case 'turn_retry_approved':
      return 'Next attempt authorized';
    case 'turn_reserved':
      return 'Turn reserved';
    default:
      return status;
  }
}

/**
 * Direct exhausted originals only. Generic turns_exhausted stays read-only;
 * replies, Work terms, automatic Work, or an incomplete/non-exhausted pair
 * never expose retire.
 */
export function canRetireHandoff(entry: HandoffEntry): boolean {
  return (
    entry.status === 'retirement_ready' &&
    !entry.replyTo &&
    entry.requestedWork === undefined &&
    entry.automaticTaskId === undefined &&
    entry.reservedTurns !== undefined &&
    entry.turnLimit !== undefined &&
    entry.turnLimit > 0 &&
    entry.reservedTurns === entry.turnLimit
  );
}

const messageId = /^[A-Za-z0-9_-]{1,128}$/;
const pendingPrivateStatuses = new Set(['accepted', 'queued', 'paused', 'prepared']);

/** Opaque IDs match the Team host: non-empty, trimmed, at most 128 UTF-8 bytes, no controls. */
export function opaqueId(value: string): boolean {
  return (
    value.length > 0 &&
    value.trim() === value &&
    new TextEncoder().encode(value).length <= 128 &&
    !/\p{Cc}/u.test(value)
  );
}

/** Pending private requests eligible as Work offer correlation IDs for run-claimed. */
export function eligiblePendingPrivateRequests(entries: readonly HandoffEntry[]): HandoffEntry[] {
  return entries.filter(
    (entry) =>
      !entry.replyTo &&
      !entry.automaticTaskId &&
      pendingPrivateStatuses.has(entry.status) &&
      messageId.test(entry.handoffId) &&
      opaqueId(entry.senderAgentId) &&
      opaqueId(entry.recipientAgentId),
  );
}

const presence = z
  .object({
    agentId: z.string().refine((id) => id.trim().length > 0),
    agentRevision: z.bigint().positive(),
    availability: z.enum(['offline', 'unknown', 'ready', 'busy', 'blocked', 'draining']),
    condition: z.enum(['', 'rate_limit', 'authentication', 'budget', 'approval', 'input', 'failed']),
    deliveryCapability: z.enum(['', 'on_user_prompt', 'autonomous_idle_wake', 'private_role_worker']),
    expiresAtMs: z.bigint().nonnegative().max(8640000000000000n),
    privateRoleId: z.string().optional(),
    privateMaxBudget: z.bigint().optional(),
    historyCapacity: z.enum(['available', 'low', 'exhausted']).optional(),
  })
  .refine((agent) =>
    agent.availability === 'offline'
      ? agent.expiresAtMs === 0n && !agent.condition && !agent.deliveryCapability
      : agent.expiresAtMs > 0n && !!agent.deliveryCapability,
  )
  .refine((agent) => {
    const roleId = agent.privateRoleId;
    const maxBudget = agent.privateMaxBudget;
    if (roleId === undefined && maxBudget === undefined) return true;
    if (roleId === undefined || maxBudget === undefined) return false;
    return (
      agent.deliveryCapability === 'private_role_worker' &&
      agent.availability === 'ready' &&
      !agent.condition &&
      opaqueId(roleId) &&
      maxBudget > 0n
    );
  });

const observations = z.array(presence).max(128);
export type AgentPresence = z.infer<typeof presence>;

export type HandoffActivity = {
  agents: AgentPresence[];
  entries: HandoffEntry[];
  canControl: boolean;
  canManageWork: boolean;
  canManageRoles?: boolean;
  /** True only for hosts offering signed operator delegation. Absent on older hosts. */
  canManageDelegations?: boolean;
  /** Observation only: host exposes session-input review choice. Absent on older hosts. */
  sessionInputEnabled?: boolean;
  /** Exclusive cursor for the next older page. Absent when the host has no more. */
  nextBeforeHandoffId?: string;
};

const handoffActions = [
  'pause',
  'resume',
  'cancel',
  'request_review',
  'approve_delivery',
  'retire',
  'approve_turn_2',
  'approve_turn_3',
] as const;
export type HandoffAction = (typeof handoffActions)[number];

function isHandoffAction(value: string): value is HandoffAction {
  return handoffActions.some((action) => action === value);
}

/**
 * Detached handoffs waiting for a signed retry. Replies and role-addressed
 * messages are eligible. Only a verified 1-of-3 or 2-of-3 reservation pair
 * exposes the matching approve_turn action.
 */
export function turnRetryAction(
  entry: HandoffEntry,
): Extract<HandoffAction, 'approve_turn_2' | 'approve_turn_3'> | undefined {
  if (entry.status !== 'turn_retry_ready' || entry.turnLimit !== 3) return undefined;
  if (entry.reservedTurns === 1) return 'approve_turn_2';
  if (entry.reservedTurns === 2) return 'approve_turn_3';
  return undefined;
}

export type HandoffDecision = {
  revision: bigint;
  action: HandoffAction;
  actorId: string;
  reason: string;
  timestampMs: bigint;
};

export type HandoffHistory = {
  decisions: HandoffDecision[];
  nextBeforeRevision: bigint;
};

export type ActivityClient = {
  getActivity(project: string, teamId: string, signal: AbortSignal, beforeHandoffId?: string): Promise<HandoffActivity>;
  controlHandoff(input: {
    project: string;
    teamId: string;
    handoffId: string;
    expectedRevision: bigint;
    action: HandoffAction;
    reason: string;
    requestId: string;
    signal?: AbortSignal;
  }): Promise<HandoffEntry>;
  getHandoffHistory(input: {
    project: string;
    teamId: string;
    handoffId: string;
    beforeRevision?: bigint;
    signal?: AbortSignal;
  }): Promise<HandoffHistory>;
  /**
   * Closed six-message review cycle anchored on the private role review request.
   * Absent on clients that do not yet expose GetReviewCycle.
   */
  getReviewCycle?(input: {
    project: string;
    teamId: string;
    reviewHandoffId: string;
    signal?: AbortSignal;
  }): Promise<HandoffEntry[]>;
};

const maxHistoryPage = 20;
const maxActivityPage = 100;
const maxTimestampMs = 8640000000000000n;

function invalidActivity(): never {
  throw new ConnectError('Invalid activity response.', Code.DataLoss);
}

function requestedWork(value: HandoffRequestedWork | undefined, replyTo: string): HandoffRequestedWork | undefined {
  if (value === undefined) return undefined;
  if (replyTo) invalidActivity();
  const { roleId, budget, requiredCapabilities } = value;
  if (
    !opaqueId(roleId) ||
    budget <= 0n ||
    requiredCapabilities.length > maxRequiredCapabilities ||
    new Set(requiredCapabilities).size !== requiredCapabilities.length ||
    requiredCapabilities.some((capability) => !opaqueId(capability))
  )
    invalidActivity();
  return {
    roleId,
    budget,
    requiredCapabilities: requiredCapabilities.slice(),
  };
}

/** Host-issued private Work only: 32 lowercase hex chars, never on replies. */
function automaticTaskId(value: string, requested: HandoffRequestedWork | undefined): string | undefined {
  if (!value) return undefined;
  if (!requested || !automaticTaskIdPattern.test(value)) invalidActivity();
  return value;
}

/** Optional host Work progress: only with verified automatic task + requested terms. */
function automaticWorkStatus(
  value: teamCollaboration.HandoffActivity,
  taskId: string | undefined,
  requested: HandoffRequestedWork | undefined,
): AutomaticWorkStatus | undefined {
  const field = teamCollaboration.HandoffActivitySchema.field.automaticWorkStatus;
  if (!isFieldSet(value, field)) return undefined;
  const result = workProgress.safeParse(value.automaticWorkStatus);
  if (!taskId || !requested || value.replyTo || !result.success) invalidActivity();
  return result.data;
}

function forwardedFrom(value: teamCollaboration.HandoffActivity): string | undefined {
  if (!isFieldSet(value, teamCollaboration.HandoffActivitySchema.field.forwardedFrom)) return undefined;
  if (value.replyTo || value.forwardedFrom === value.handoffId || !opaqueId(value.forwardedFrom)) invalidActivity();
  return value.forwardedFrom;
}

/**
 * Paired host turn usage. Both absent on older hosts; incomplete pairs, a zero
 * limit, or reserved above the limit are rejected. Explicit zero reserved is kept.
 */
function automaticTurns(
  value: teamCollaboration.HandoffActivity,
): { reservedTurns: number; turnLimit: number } | undefined {
  const fields = teamCollaboration.HandoffActivitySchema.field;
  const hasReserved = isFieldSet(value, fields.reservedTurns);
  const hasLimit = isFieldSet(value, fields.turnLimit);
  if (!hasReserved && !hasLimit) return undefined;
  if (!hasReserved || !hasLimit) invalidActivity();
  const reservedTurns = value.reservedTurns;
  const turnLimit = value.turnLimit;
  if (turnLimit === 0 || reservedTurns > turnLimit) invalidActivity();
  return { reservedTurns, turnLimit };
}

function entry(value: teamCollaboration.HandoffActivity): HandoffEntry {
  if (
    !value.handoffId ||
    !value.senderAgentId ||
    !value.recipientAgentId ||
    !value.status ||
    !value.revision ||
    value.timestampMs <= 0n ||
    value.timestampMs > maxTimestampMs
  )
    invalidActivity();
  const decoded = requestedWork(value.requestedWork, value.replyTo);
  const taskId = automaticTaskId(value.automaticTaskId, decoded);
  const workStatus = automaticWorkStatus(value, taskId, decoded);
  const prior = forwardedFrom(value);
  const turns = automaticTurns(value);
  return {
    handoffId: value.handoffId,
    senderAgentId: value.senderAgentId,
    recipientAgentId: value.recipientAgentId,
    status: value.status,
    replyTo: value.replyTo,
    revision: value.revision,
    timestampMs: value.timestampMs,
    ...(decoded !== undefined ? { requestedWork: decoded } : {}),
    ...(taskId !== undefined ? { automaticTaskId: taskId } : {}),
    ...(workStatus !== undefined ? { automaticWorkStatus: workStatus } : {}),
    ...(prior !== undefined ? { forwardedFrom: prior } : {}),
    ...(turns !== undefined ? turns : {}),
  };
}

function decision(value: teamCollaboration.HandoffDecision): HandoffDecision {
  if (
    value.revision < 2n ||
    !isHandoffAction(value.action) ||
    !value.actorId.trim() ||
    !value.reason.trim() ||
    value.timestampMs <= 0n ||
    value.timestampMs > maxTimestampMs
  )
    throw new ConnectError('Invalid history response.', Code.DataLoss);
  return {
    revision: value.revision,
    action: value.action,
    actorId: value.actorId,
    reason: value.reason,
    timestampMs: value.timestampMs,
  };
}

function history(value: teamCollaboration.GetHandoffHistoryResponse, before?: bigint): HandoffHistory {
  if (value.decisions.length > maxHistoryPage) throw new ConnectError('Invalid history response.', Code.DataLoss);
  const decisions = value.decisions.map(decision);
  let previous = before;
  for (const item of decisions) {
    if (previous !== undefined && item.revision >= previous)
      throw new ConnectError('Invalid history response.', Code.DataLoss);
    previous = item.revision;
  }
  const nextBeforeRevision = value.nextBeforeRevision;
  if (nextBeforeRevision < 0n) throw new ConnectError('Invalid history response.', Code.DataLoss);
  if (nextBeforeRevision !== 0n) {
    const oldest = decisions.at(-1)?.revision;
    // Exclusive cursor for the next page is the oldest revision in this page.
    if (oldest === undefined || nextBeforeRevision !== oldest)
      throw new ConnectError('Invalid history response.', Code.DataLoss);
  }
  return { decisions, nextBeforeRevision };
}

function repliesTo(reply: HandoffEntry, request: HandoffEntry) {
  return (
    !request.replyTo &&
    reply.replyTo === request.handoffId &&
    reply.senderAgentId === request.recipientAgentId &&
    reply.recipientAgentId === request.senderAgentId &&
    !reply.requestedWork &&
    !reply.forwardedFrom
  );
}

// The host orders these pairs by their verified relationships, independent of clocks.
function reviewCycle(wire: teamCollaboration.HandoffActivity[], reviewHandoffId: string): HandoffEntry[] {
  if (wire.length !== 6) invalidActivity();
  const entries = wire.map(entry);
  if (new Set(entries.map((item) => item.handoffId)).size !== 6) invalidActivity();
  if (entries.some((item) => item.status !== 'acknowledged' || !messageId.test(item.handoffId))) invalidActivity();

  const [original, implementation, review, feedback, revision, finalReply] = entries;
  if (!original || !implementation || !review || !feedback || !revision || !finalReply) invalidActivity();
  const agents = [original.senderAgentId, original.recipientAgentId, review.recipientAgentId];
  if (new Set(agents).size !== 3 || !agents.every(opaqueId)) invalidActivity();
  if (
    !repliesTo(implementation, original) ||
    !repliesTo(feedback, review) ||
    !repliesTo(finalReply, revision) ||
    original.forwardedFrom ||
    original.requestedWork ||
    review.handoffId !== reviewHandoffId ||
    review.forwardedFrom !== implementation.handoffId ||
    !review.requestedWork ||
    !review.automaticTaskId ||
    review.automaticWorkStatus !== 'completed' ||
    review.senderAgentId !== original.senderAgentId ||
    revision.forwardedFrom !== feedback.handoffId ||
    revision.requestedWork ||
    revision.senderAgentId !== original.senderAgentId ||
    revision.recipientAgentId !== original.recipientAgentId
  )
    invalidActivity();
  return entries;
}

export function activityClient(tag: string): ActivityClient {
  const client = createClient(teamCollaboration.TeamCollaborationService, teamTransport(tag));
  return {
    async getActivity(
      project: string,
      teamId: string,
      signal: AbortSignal,
      beforeHandoffId?: string,
    ): Promise<HandoffActivity> {
      if (beforeHandoffId !== undefined && !messageId.test(beforeHandoffId))
        throw new ConnectError('Invalid activity request.', Code.InvalidArgument);
      const response = await client.getActivity(
        {
          projectId: { value: project },
          teamId: { value: teamId },
          ...(beforeHandoffId !== undefined ? { beforeHandoffId } : {}),
        },
        { signal },
      );
      if (response.entries.length > maxActivityPage) invalidActivity();
      const entries = response.entries.map(entry);
      if (new Set(entries.map((item) => item.handoffId)).size !== entries.length) invalidActivity();
      if (beforeHandoffId !== undefined && entries.some((item) => item.handoffId === beforeHandoffId))
        invalidActivity();
      // Absent scalar fields have protobuf defaults on the prototype.
      // Read the explicit presence bits before treating a cursor as set.
      const nextField = teamCollaboration.GetActivityResponseSchema.field.nextBeforeHandoffId;
      let nextBeforeHandoffId: string | undefined;
      if (isFieldSet(response, nextField)) {
        if (!messageId.test(response.nextBeforeHandoffId)) invalidActivity();
        // A continuation cursor is only valid on a full page of exclusive rows.
        if (entries.length !== maxActivityPage) invalidActivity();
        const oldest = entries.at(-1)?.handoffId;
        if (oldest === undefined || response.nextBeforeHandoffId !== oldest) invalidActivity();
        nextBeforeHandoffId = response.nextBeforeHandoffId;
      }
      const fields = teamCollaboration.ManagedAgentPresenceSchema.field;
      const agents = observations.safeParse(
        response.agents.map((agent) => ({
          agentId: agent.agentId,
          agentRevision: agent.agentRevision,
          availability: agent.availability,
          condition: agent.condition,
          deliveryCapability: agent.deliveryCapability,
          expiresAtMs: agent.expiresAtMs,
          ...(isFieldSet(agent, fields.privateRoleId) && { privateRoleId: agent.privateRoleId }),
          ...(isFieldSet(agent, fields.privateMaxBudget) && { privateMaxBudget: agent.privateMaxBudget }),
          ...(isFieldSet(agent, fields.historyCapacity) && { historyCapacity: agent.historyCapacity }),
        })),
      );
      if (!agents.success) throw new ConnectError('Invalid Agent presence.', Code.DataLoss);
      return {
        agents: agents.data,
        entries,
        canControl: response.canControl,
        canManageWork: response.canManageWork,
        ...(response.canManageRoles && { canManageRoles: true }),
        ...(response.canManageDelegations && { canManageDelegations: true }),
        ...(response.sessionInputEnabled && { sessionInputEnabled: true }),
        ...(nextBeforeHandoffId !== undefined ? { nextBeforeHandoffId } : {}),
      };
    },

    async controlHandoff(input: {
      project: string;
      teamId: string;
      handoffId: string;
      expectedRevision: bigint;
      action: HandoffAction;
      reason: string;
      requestId: string;
      signal?: AbortSignal;
    }): Promise<HandoffEntry> {
      const { entry: updated } = await client.controlHandoff(
        {
          projectId: { value: input.project },
          teamId: { value: input.teamId },
          handoffId: input.handoffId,
          expectedRevision: input.expectedRevision,
          action: input.action,
          reason: input.reason,
          requestId: input.requestId,
        },
        {
          signal: input.signal,
        },
      );
      const verified = updated && entry(updated);
      if (!verified || verified.handoffId !== input.handoffId)
        throw new ConnectError('Invalid control response.', Code.DataLoss);
      return verified;
    },

    async getHandoffHistory(input: {
      project: string;
      teamId: string;
      handoffId: string;
      beforeRevision?: bigint;
      signal?: AbortSignal;
    }): Promise<HandoffHistory> {
      if (!input.handoffId) throw new ConnectError('Invalid history request.', Code.InvalidArgument);
      if (input.beforeRevision !== undefined && input.beforeRevision <= 0n)
        throw new ConnectError('Invalid history request.', Code.InvalidArgument);
      const response = await client.getHandoffHistory(
        {
          projectId: { value: input.project },
          teamId: { value: input.teamId },
          handoffId: input.handoffId,
          ...(input.beforeRevision !== undefined ? { beforeRevision: input.beforeRevision } : {}),
        },
        { signal: input.signal },
      );
      return history(response, input.beforeRevision);
    },

    async getReviewCycle(input: {
      project: string;
      teamId: string;
      reviewHandoffId: string;
      signal?: AbortSignal;
    }): Promise<HandoffEntry[]> {
      if (!messageId.test(input.reviewHandoffId))
        throw new ConnectError('Invalid review cycle request.', Code.InvalidArgument);
      const response = await client.getReviewCycle(
        {
          projectId: { value: input.project },
          teamId: { value: input.teamId },
          reviewHandoffId: input.reviewHandoffId,
        },
        { signal: input.signal },
      );
      return reviewCycle(response.entries, input.reviewHandoffId);
    },
  };
}
