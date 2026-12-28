import { Code, ConnectError, createClient } from '@connectrpc/connect';
import { createConnectTransport } from '@connectrpc/connect-web';
import { teamCollaboration } from '@trogonai/proto';

import { sessionFetch } from '@/lib/console-session';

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
  const client = createClient(
    teamCollaboration.TeamCollaborationService,
    createConnectTransport({
      baseUrl: window.location.origin,
      useBinaryFormat: true,
      defaultTimeoutMs: 15_000,
      fetch: async (url, init) => {
        const reply = await sessionFetch(url, init);
        if (reply.status === 401 || (reply.status === 409 && reply.headers.get('TrogonAI-Session') === 'mismatch'))
          throw new ConnectError('Sign in again.', Code.Unauthenticated);
        return reply;
      },
    }),
  );

  return {
    async getActivity(project: string, teamId: string, signal: AbortSignal): Promise<HandoffActivity> {
      const trace = crypto.randomUUID().replaceAll('-', '');
      const span = crypto.randomUUID().replaceAll('-', '').slice(0, 16);
      const response = await client.getActivity(
        { projectId: { value: project }, teamId: { value: teamId } },
        { signal, headers: { 'TrogonAI-Session': tag, traceparent: `00-${trace}-${span}-01` } },
      );
      const entries = response.entries.map(entry);
      if (new Set(entries.map((item) => item.handoffId)).size !== entries.length)
        throw new ConnectError('Invalid activity response.', Code.DataLoss);
      return { entries, canControl: response.canControl };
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
      const trace = crypto.randomUUID().replaceAll('-', '');
      const span = crypto.randomUUID().replaceAll('-', '').slice(0, 16);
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
          headers: { 'TrogonAI-Session': tag, traceparent: `00-${trace}-${span}-01` },
        },
      );
      const verified = updated && entry(updated);
      if (!verified || verified.handoffId !== input.handoffId)
        throw new ConnectError('Invalid control response.', Code.DataLoss);
      return verified;
    },
  };
}
