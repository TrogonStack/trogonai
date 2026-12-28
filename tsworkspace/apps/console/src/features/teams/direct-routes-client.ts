import { Code, ConnectError, createClient } from '@connectrpc/connect';
import { teamCollaboration } from '@trogonai/proto';

import { teamTransport } from './team-transport';

export type DirectRoutesMode = 'mesh' | 'supervisor';

export type DirectRoutes = {
  revision: bigint;
  mode: DirectRoutesMode;
  supervisorAgentId: string;
};

export type DirectRoutesClient = {
  getDirectRoutes(projectId: string, teamId: string, signal?: AbortSignal): Promise<DirectRoutes>;
  setDirectRoutes(input: {
    projectId: string;
    teamId: string;
    expectedRevision: bigint;
    requestId: string;
    mode: DirectRoutesMode;
    supervisorAgentId: string;
    signal?: AbortSignal;
  }): Promise<DirectRoutes>;
};

function routes(
  value: teamCollaboration.GetDirectRoutesResponse | teamCollaboration.SetDirectRoutesResponse,
): DirectRoutes {
  if (value.revision <= 0n) throw new ConnectError('Invalid direct routes response.', Code.DataLoss);
  if (value.mode === 'mesh') {
    if (value.supervisorAgentId !== undefined) throw new ConnectError('Invalid direct routes response.', Code.DataLoss);
    return { revision: value.revision, mode: 'mesh', supervisorAgentId: '' };
  }
  if (value.mode === 'supervisor') {
    if (!value.supervisorAgentId?.value.trim())
      throw new ConnectError('Invalid direct routes response.', Code.DataLoss);
    return { revision: value.revision, mode: 'supervisor', supervisorAgentId: value.supervisorAgentId.value };
  }
  throw new ConnectError('Invalid direct routes response.', Code.DataLoss);
}

export function directRoutesClient(tag: string): DirectRoutesClient {
  const client = createClient(teamCollaboration.TeamCollaborationService, teamTransport(tag));
  return {
    async getDirectRoutes(projectId: string, teamId: string, signal?: AbortSignal): Promise<DirectRoutes> {
      const response = await client.getDirectRoutes(
        { projectId: { value: projectId }, teamId: { value: teamId } },
        { signal },
      );
      return routes(response);
    },

    async setDirectRoutes(input: {
      projectId: string;
      teamId: string;
      expectedRevision: bigint;
      requestId: string;
      mode: DirectRoutesMode;
      supervisorAgentId: string;
      signal?: AbortSignal;
    }): Promise<DirectRoutes> {
      if (!input.requestId.trim()) throw new ConnectError('Invalid direct routes request.', Code.InvalidArgument);
      if (input.expectedRevision <= 0n) throw new ConnectError('Invalid direct routes request.', Code.InvalidArgument);
      if (input.mode === 'mesh') {
        if (input.supervisorAgentId !== '')
          throw new ConnectError('Invalid direct routes request.', Code.InvalidArgument);
      } else if (!input.supervisorAgentId.trim()) {
        throw new ConnectError('Invalid direct routes request.', Code.InvalidArgument);
      }
      const response = await client.setDirectRoutes(
        {
          projectId: { value: input.projectId },
          teamId: { value: input.teamId },
          expectedRevision: input.expectedRevision,
          requestId: input.requestId,
          mode: input.mode,
          supervisorAgentId: input.mode === 'mesh' ? undefined : { value: input.supervisorAgentId },
        },
        { signal: input.signal },
      );
      const verified = routes(response);
      if (verified.revision !== input.expectedRevision + 1n)
        throw new ConnectError('Direct routes changed.', Code.Aborted);
      if (verified.mode !== input.mode) throw new ConnectError('Invalid direct routes response.', Code.DataLoss);
      if (input.mode === 'supervisor' && verified.supervisorAgentId !== input.supervisorAgentId)
        throw new ConnectError('Invalid direct routes response.', Code.DataLoss);
      return verified;
    },
  };
}
