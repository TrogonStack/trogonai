import { request } from 'node:http';

import { headerValues, type ConsoleRequest, type ConsoleResponse } from './console-http.ts';
import { RelayStartupError } from './provider-relay.ts';

export const getTeamPath = '/trogonai.teams.v1alpha1.TeamService/GetTeam';
export const teamMembershipPaths: ReadonlySet<string> = new Set(
  ['CreateTeam', 'AddMember', 'RemoveMember'].map((method) => getTeamPath.replace('GetTeam', method)),
);
export const teamCollaborationService = 'trogonai.teams.v1alpha1.TeamCollaborationService';
export const teamCollaborationPaths: ReadonlySet<string> = new Set(
  ['GetActivity', 'ControlHandoff', 'GetHandoffHistory', 'GetDirectRoutes', 'SetDirectRoutes', 'GetReviewCycle'].map(
    (method) => '/' + teamCollaborationService + '/' + method,
  ),
);
export const teamChannelService = 'trogonai.teams.v1alpha1.TeamChannelService';
export const teamChannelPaths: ReadonlySet<string> = new Set(
  [
    'CreateChannel',
    'JoinChannel',
    'LeaveChannel',
    'ArchiveChannel',
    'PostToChannel',
    'AdvanceReaderCursor',
    'ReadChannel',
    'ListChannels',
  ].map((method) => '/' + teamChannelService + '/' + method),
);
export const teamRoleService = 'trogonai.teams.v1alpha1.TeamRoleService';
export const teamRolePaths: ReadonlySet<string> = new Set(
  ['GetRoleGrant', 'ReduceRoleGrant', 'RevokeRoleGrant'].map((method) => '/' + teamRoleService + '/' + method),
);
export const teamDelegationService = 'trogonai.teams.v1alpha1.TeamDelegationService';
export const teamDelegationPaths: ReadonlySet<string> = new Set(
  ['GetDelegation', 'GrantDelegation', 'ReduceDelegation', 'RevokeDelegation'].map(
    (method) => '/' + teamDelegationService + '/' + method,
  ),
);
export const teamWorkService = 'trogonai.teams.v1alpha1.TeamWorkService';
export const teamWorkPaths: ReadonlySet<string> = new Set(
  ['OfferWork', 'OfferPrivateWork', 'CancelWork', 'GetWork'].map((method) => '/' + teamWorkService + '/' + method),
);
export const teamJobService = 'trogonai.teams.v1alpha1.TeamJobService';
export const teamJobPaths: ReadonlySet<string> = new Set(
  ['OpenJob', 'CancelJob', 'GetJob'].map((method) => '/' + teamJobService + '/' + method),
);
export const teamInputService = 'trogonai.teams.v1alpha1.TeamInputService';
export const teamInputPaths: ReadonlySet<string> = new Set(
  ['GetSessionInput', 'AnswerSessionInput'].map((method) => '/' + teamInputService + '/' + method),
);
export const teamToolPermissionService = 'trogonai.teams.v1alpha1.TeamToolPermissionService';
export const teamToolPermissionPaths: ReadonlySet<string> = new Set(
  ['GetSessionToolPermission', 'DecideSessionToolPermission'].map(
    (method) => '/' + teamToolPermissionService + '/' + method,
  ),
);
export const workflowService = 'trogonai.workflow_management.v1alpha1.WorkflowManagementService';
export const workflowPaths: ReadonlySet<string> = new Set(
  ['ListWorkflows', 'SaveWorkflow', 'DeleteWorkflow', 'StartRun', 'ListRuns', 'GetRun', 'ControlRun'].map(
    (method) => '/' + workflowService + '/' + method,
  ),
);

export function upstreamPort(module: 'TEAMS' | 'WORKFLOWS', value?: string) {
  if (!value) return undefined;
  const match = /^http:\/\/127\.0\.0\.1:([1-9]\d{0,4})\/?$/.exec(value);
  if (!match || Number(match[1]) > 65535)
    throw new RelayStartupError('Set TROGONAI_' + module + '_UPSTREAM_URL to http://127.0.0.1:<port>.');
  return Number(match[1]);
}

export function rpcPort(target: string, workflows?: number, teams?: number, membership?: number) {
  if (teamMembershipPaths.has(target)) return membership;
  if (
    target === getTeamPath ||
    teamCollaborationPaths.has(target) ||
    teamChannelPaths.has(target) ||
    teamRolePaths.has(target) ||
    teamDelegationPaths.has(target) ||
    teamWorkPaths.has(target) ||
    teamJobPaths.has(target) ||
    teamInputPaths.has(target) ||
    teamToolPermissionPaths.has(target)
  )
    return teams;
  if (workflowPaths.has(target)) return workflows;
}

export async function forwardRpc(
  req: ConsoleRequest,
  res: ConsoleResponse,
  port: number,
  authorize: (tag: string) => Promise<string | 'changed' | undefined>,
) {
  if (req.method !== 'POST') return res.writeHead(404).end();
  const tags = headerValues(req, 'trogonai-session');
  if (tags?.length !== 1 || !/^[A-Za-z0-9_-]+$/.test(tags[0])) return res.writeHead(401).end();
  const headers: Record<string, string> = {};
  for (const name of [
    'origin',
    'content-type',
    'content-length',
    'connect-protocol-version',
    'connect-timeout-ms',
    'traceparent',
  ]) {
    const values = headerValues(req, name);
    if (!values) continue;
    if (values.length !== 1) return res.writeHead(400).end();
    headers[name] = values[0];
  }
  if (headers['content-type'] !== 'application/proto' || headers['connect-protocol-version'] !== '1')
    return res.writeHead(415).end();
  const authorization = await authorize(tags[0]);
  if (res.destroyed) return;
  if (authorization === 'changed') return res.writeHead(409, { 'TrogonAI-Session': 'mismatch' }).end();
  if (!authorization) return res.writeHead(401).end();
  const call = request({
    host: '127.0.0.1',
    port,
    path: req.url,
    method: 'POST',
    headers: { ...headers, authorization },
    agent: false,
    signal: AbortSignal.timeout(75_000),
  });
  const fail = () => {
    if (res.headersSent) res.destroy();
    else res.writeHead(502).end();
  };
  req.once('error', () => call.destroy());
  res.once('close', () => call.destroy());
  call.once('error', fail);
  call.once('response', (reply) => {
    reply.once('error', fail);
    const types = reply.headersDistinct['content-type'];
    const type = types?.length === 1 ? types[0].split(';', 1)[0] : undefined;
    const status = reply.statusCode;
    if (status === 200 && type === 'application/proto') {
      res.setHeader('Content-Type', 'application/proto');
    } else if (status !== undefined && status >= 400 && status < 600 && type === 'application/json') {
      res.setHeader('Content-Type', 'application/json');
    } else {
      reply.resume();
      return fail();
    }
    res.setHeader('Cache-Control', 'no-store');
    res.statusCode = status;
    reply.pipe(res);
  });
  req.pipe(call);
}
