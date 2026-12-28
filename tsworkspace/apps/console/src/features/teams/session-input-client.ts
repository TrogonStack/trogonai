import { isFieldSet } from '@bufbuild/protobuf';
import { Code, ConnectError, createClient } from '@connectrpc/connect';
import { teamInput } from '@trogonai/proto';

import { teamTransport } from './team-transport';

const maxTimestampMs = 8640000000000000n;
const handoffIdPattern = /^[A-Za-z0-9_-]{1,128}$/;

export const sessionInputDecisions = ['correctness', 'security', 'performance', 'decline'] as const;
export type SessionInputDecision = (typeof sessionInputDecisions)[number];

export const sessionInputStates = ['pending', 'answered', 'declined', 'expired', 'withdrawn'] as const;
export type SessionInputState = (typeof sessionInputStates)[number];

export const sessionInputChoices = ['correctness', 'security', 'performance'] as const;
export type SessionInputChoice = (typeof sessionInputChoices)[number];

export type SessionInputView = {
  requestId: string;
  handoffId: string;
  revision: bigint;
  expiresAtMs: bigint;
  state: SessionInputState;
  choice?: SessionInputChoice;
};

export type SessionInputRef = {
  projectId: string;
  teamId: string;
  handoffId: string;
};

export type SessionInputClient = {
  getSessionInput(input: SessionInputRef & { signal?: AbortSignal }): Promise<SessionInputView>;
  answerSessionInput(
    input: SessionInputRef & {
      requestId: string;
      expectedRevision: bigint;
      decision: SessionInputDecision;
      signal?: AbortSignal;
    },
  ): Promise<SessionInputView>;
};

function invalid(message = 'Invalid session input response.'): never {
  throw new ConnectError(message, Code.DataLoss);
}

function invalidRequest(message = 'Invalid session input request.'): never {
  throw new ConnectError(message, Code.InvalidArgument);
}

function isDecision(value: string): value is SessionInputDecision {
  return (sessionInputDecisions as readonly string[]).includes(value);
}

function isState(value: string): value is SessionInputState {
  return (sessionInputStates as readonly string[]).includes(value);
}

function isChoice(value: string): value is SessionInputChoice {
  return (sessionInputChoices as readonly string[]).includes(value);
}

function scope(input: SessionInputRef) {
  return {
    projectId: { value: input.projectId },
    teamId: { value: input.teamId },
    handoffId: input.handoffId,
  };
}

function view(input: teamInput.SessionInput | undefined, expected: SessionInputRef): SessionInputView {
  if (!input?.requestId.trim()) invalid();
  if (!handoffIdPattern.test(input.handoffId) || input.handoffId !== expected.handoffId) invalid();
  if (input.revision <= 0n) invalid();
  if (input.expiresAtMs <= 0n || input.expiresAtMs > maxTimestampMs) invalid();
  if (!isState(input.state)) invalid();
  const hasChoice = isFieldSet(input, teamInput.SessionInputSchema.field.choice);
  if (input.state === 'answered') {
    if (!hasChoice || !isChoice(input.choice)) invalid();
    return {
      requestId: input.requestId,
      handoffId: input.handoffId,
      revision: input.revision,
      expiresAtMs: input.expiresAtMs,
      state: input.state,
      choice: input.choice,
    };
  }
  if (hasChoice) invalid();
  return {
    requestId: input.requestId,
    handoffId: input.handoffId,
    revision: input.revision,
    expiresAtMs: input.expiresAtMs,
    state: input.state,
  };
}

export function sessionInputClient(tag: string): SessionInputClient {
  const client = createClient(teamInput.TeamInputService, teamTransport(tag));
  return {
    async getSessionInput(input) {
      if (!input.projectId.trim() || !input.teamId.trim()) invalidRequest();
      if (!handoffIdPattern.test(input.handoffId)) invalidRequest();
      const response = await client.getSessionInput(scope(input), { signal: input.signal });
      return view(response.input, input);
    },

    async answerSessionInput(input) {
      if (!input.projectId.trim() || !input.teamId.trim()) invalidRequest();
      if (!handoffIdPattern.test(input.handoffId)) invalidRequest();
      if (!input.requestId.trim()) invalidRequest();
      if (input.expectedRevision <= 0n) invalidRequest();
      if (!isDecision(input.decision)) invalidRequest();
      const response = await client.answerSessionInput(
        {
          ...scope(input),
          requestId: input.requestId,
          expectedRevision: input.expectedRevision,
          decision: input.decision,
        },
        { signal: input.signal },
      );
      const verified = view(response.input, input);
      if (verified.requestId !== input.requestId) invalid();
      if (verified.revision <= input.expectedRevision) {
        throw new ConnectError('Session input changed.', Code.Aborted);
      }
      if (input.decision === 'decline') {
        if (verified.state !== 'declined' || verified.choice !== undefined) invalid();
      } else if (verified.state !== 'answered' || verified.choice !== input.decision) {
        invalid();
      }
      return verified;
    },
  };
}
