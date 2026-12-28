import { Code, ConnectError, createClient } from '@connectrpc/connect';
import { createConnectTransport } from '@connectrpc/connect-web';
import { teams } from '@trogonai/proto';

import { sessionFetch } from '@/lib/console-session';

export type Roster = {
  tenant: string;
  project: string;
  teamId: string;
  revision: bigint;
  members: string[];
};

export function rosterClient(tag: string) {
  const client = createClient(
    teams.TeamService,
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

  return async (project: string, teamId: string, signal: AbortSignal): Promise<Roster> => {
    const trace = crypto.randomUUID().replaceAll('-', '');
    const span = crypto.randomUUID().replaceAll('-', '').slice(0, 16);
    const { team } = await client.getTeam(
      { projectId: { value: project }, teamId: { value: teamId } },
      { signal, headers: { 'TrogonAI-Session': tag, traceparent: `00-${trace}-${span}-01` } },
    );
    const tenant = team?.scope?.tenantId?.value;
    const members = team?.memberIds.map((id) => id.value);
    if (
      !tenant ||
      team?.scope?.projectId?.value !== project ||
      team.scope.teamId?.value !== teamId ||
      !team.revision ||
      !members ||
      members.some((id) => !id) ||
      new Set(members).size !== members.length
    )
      throw new ConnectError('Invalid roster response.', Code.DataLoss);
    return { tenant, project, teamId, revision: team.revision, members };
  };
}
