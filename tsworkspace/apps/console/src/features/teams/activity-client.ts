import { Code, ConnectError, createClient } from '@connectrpc/connect';
import { teamCollaboration } from '@trogonai/proto';

import { teamTransport } from './team-transport';

export type HandoffEntry = {
  handoffId: string;
  senderAgentId: string;
  recipientAgentId: string;
  status: string;
  replyTo: string;
  revision: bigint;
  timestampMs: bigint;
};

export type HandoffActivity = {
  entries: HandoffEntry[];
  canControl: boolean;
  canManageWork: boolean;
};

export type HandoffAction = 'pause' | 'resume' | 'cancel';

function entry(value: teamCollaboration.HandoffActivity): HandoffEntry {
  if (
    !value.handoffId ||
    !value.senderAgentId ||
    !value.recipientAgentId ||
    !value.status ||
    !value.revision ||
    value.timestampMs <= 0n ||
    value.timestampMs > 8640000000000000n
  )
    throw new ConnectError('Invalid activity response.', Code.DataLoss);
  return {
    handoffId: value.handoffId,
    senderAgentId: value.senderAgentId,
    recipientAgentId: value.recipientAgentId,
    status: value.status,
    replyTo: value.replyTo,
    revision: value.revision,
    timestampMs: value.timestampMs,
  };
}

export function activityClient(tag: string) {
  const client = createClient(teamCollaboration.TeamCollaborationService, teamTransport(tag));

  return {
    async getActivity(project: string, teamId: string, signal: AbortSignal): Promise<HandoffActivity> {
      const response = await client.getActivity(
        { projectId: { value: project }, teamId: { value: teamId } },
        { signal },
      );
      const entries = response.entries.map(entry);
      if (new Set(entries.map((item) => item.handoffId)).size !== entries.length)
        throw new ConnectError('Invalid activity response.', Code.DataLoss);
      return { entries, canControl: response.canControl, canManageWork: response.canManageWork };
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
  };
}
