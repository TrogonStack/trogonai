import { isFieldSet } from '@bufbuild/protobuf';
import { Code, ConnectError, createClient } from '@connectrpc/connect';
import { teamToolPermission } from '@trogonai/proto';

import { teamTransport } from './team-transport';

const maxTimestampMs = 8640000000000000n;
const idPattern = /^[A-Za-z0-9_-]{1,128}$/;
const digestBytes = 32;

export const sessionToolPermissionDecisions = ['approve_once', 'deny'] as const;
export type SessionToolPermissionDecision = (typeof sessionToolPermissionDecisions)[number];

export const sessionToolPermissionStates = [
  'pending',
  'approved',
  'denied',
  'expired',
  'withdrawn',
  'consumed',
] as const;
export type SessionToolPermissionState = (typeof sessionToolPermissionStates)[number];

export type SessionToolPermissionView = {
  requestId: string;
  handoffId: string;
  operationId: string;
  revision: bigint;
  expiresAtMs: bigint;
  state: SessionToolPermissionState;
  decision?: SessionToolPermissionDecision;
  operationName: string;
  operationSha256: Uint8Array;
  argumentsSha256: Uint8Array;
};

export type SessionToolPermissionRef = {
  projectId: string;
  teamId: string;
  handoffId: string;
  operationId: string;
};

export type SessionToolPermissionClient = {
  getSessionToolPermission(
    input: SessionToolPermissionRef & { signal?: AbortSignal },
  ): Promise<SessionToolPermissionView>;
  decideSessionToolPermission(
    input: SessionToolPermissionRef & {
      requestId: string;
      expectedRevision: bigint;
      decision: SessionToolPermissionDecision;
      signal?: AbortSignal;
    },
  ): Promise<SessionToolPermissionView>;
};

function invalid(message = 'Invalid session tool permission response.'): never {
  throw new ConnectError(message, Code.DataLoss);
}

function invalidRequest(message = 'Invalid session tool permission request.'): never {
  throw new ConnectError(message, Code.InvalidArgument);
}

function isDecision(value: string): value is SessionToolPermissionDecision {
  return (sessionToolPermissionDecisions as readonly string[]).includes(value);
}

function isState(value: string): value is SessionToolPermissionState {
  return (sessionToolPermissionStates as readonly string[]).includes(value);
}

function digest(value: Uint8Array | undefined): Uint8Array {
  if (!value || value.length !== digestBytes) invalid();
  return value;
}

function scope(input: SessionToolPermissionRef) {
  return {
    projectId: { value: input.projectId },
    teamId: { value: input.teamId },
    handoffId: input.handoffId,
    operationId: input.operationId,
  };
}

function view(
  permission: teamToolPermission.SessionToolPermission | undefined,
  expected: SessionToolPermissionRef,
): SessionToolPermissionView {
  if (!permission?.requestId.trim()) invalid();
  if (!idPattern.test(permission.handoffId) || permission.handoffId !== expected.handoffId) invalid();
  if (!idPattern.test(permission.operationId) || permission.operationId !== expected.operationId) invalid();
  if (permission.revision <= 0n) invalid();
  if (permission.expiresAtMs <= 0n || permission.expiresAtMs > maxTimestampMs) invalid();
  if (!isState(permission.state)) invalid();
  if (!/^[A-Za-z0-9_.:/-]{1,128}$/.test(permission.operationName)) invalid();
  const hasDecision = isFieldSet(permission, teamToolPermission.SessionToolPermissionSchema.field.decision);
  if (permission.state === 'approved' || permission.state === 'denied') {
    if (!hasDecision || !isDecision(permission.decision)) invalid();
    if (permission.state === 'approved' && permission.decision !== 'approve_once') invalid();
    if (permission.state === 'denied' && permission.decision !== 'deny') invalid();
    return {
      requestId: permission.requestId,
      handoffId: permission.handoffId,
      operationId: permission.operationId,
      revision: permission.revision,
      expiresAtMs: permission.expiresAtMs,
      state: permission.state,
      decision: permission.decision,
      operationName: permission.operationName,
      operationSha256: digest(permission.operationSha256),
      argumentsSha256: digest(permission.argumentsSha256),
    };
  }
  if (hasDecision) invalid();
  return {
    requestId: permission.requestId,
    handoffId: permission.handoffId,
    operationId: permission.operationId,
    revision: permission.revision,
    expiresAtMs: permission.expiresAtMs,
    state: permission.state,
    operationName: permission.operationName,
    operationSha256: digest(permission.operationSha256),
    argumentsSha256: digest(permission.argumentsSha256),
  };
}

export function sessionToolPermissionClient(tag: string): SessionToolPermissionClient {
  const client = createClient(teamToolPermission.TeamToolPermissionService, teamTransport(tag));
  return {
    async getSessionToolPermission(input) {
      if (!input.projectId.trim() || !input.teamId.trim()) invalidRequest();
      if (!idPattern.test(input.handoffId) || !idPattern.test(input.operationId)) invalidRequest();
      const response = await client.getSessionToolPermission(scope(input), { signal: input.signal });
      return view(response.permission, input);
    },

    async decideSessionToolPermission(input) {
      if (!input.projectId.trim() || !input.teamId.trim()) invalidRequest();
      if (!idPattern.test(input.handoffId) || !idPattern.test(input.operationId)) invalidRequest();
      if (!input.requestId.trim()) invalidRequest();
      if (input.expectedRevision <= 0n) invalidRequest();
      if (!isDecision(input.decision)) invalidRequest();
      const response = await client.decideSessionToolPermission(
        {
          ...scope(input),
          requestId: input.requestId,
          expectedRevision: input.expectedRevision,
          decision: input.decision,
        },
        { signal: input.signal },
      );
      const verified = view(response.permission, input);
      if (verified.requestId !== input.requestId) invalid();
      if (verified.revision <= input.expectedRevision) {
        throw new ConnectError('Session tool permission changed.', Code.Aborted);
      }
      if (input.decision === 'approve_once') {
        if (verified.state !== 'approved' || verified.decision !== 'approve_once') invalid();
      } else if (verified.state !== 'denied' || verified.decision !== 'deny') {
        invalid();
      }
      return verified;
    },
  };
}
