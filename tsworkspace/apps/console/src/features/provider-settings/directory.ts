import { Code, ConnectError, createClient } from '@connectrpc/connect';
import { createConnectTransport } from '@connectrpc/connect-web';
import {
  ProviderActivationService,
  ProviderConnectionLifecycle,
  ProviderConnectionStatusService,
  ProviderCredentialService,
  ProviderEnrollmentService,
  ProviderRegistrationService,
  ProviderRevocationService,
  ProviderSessionService,
  ProviderValidationService,
  type ActivateConnectionRequest,
  type RegisterConnectionRequest,
  type RegisterConnectionResponse,
  type RevokeConnectionRequest,
  type RunSessionTurnRequest,
  type RunSessionTurnResponse,
  type ValidateConnectionRequest,
} from '@trogonai/proto';

import { parseSecretRefId, type SecretRefId } from '@/features/secrets/domain/secret-ref';

export const openAI = { providerId: 'openai', baseUrl: 'https://api.openai.com/v1' } as const;

export const bedrock = {
  providerId: 'bedrock',
  region: 'us-east-1',
  baseUrl: 'https://bedrock-runtime.us-east-1.amazonaws.com',
} as const;

export type ProviderScope = typeof openAI | typeof bedrock;
export type CredentialOption = {
  secretRef: SecretRefId;
  displayName: string;
  connectionId: string;
  servedModel: string;
};

export type CredentialDirectory = { references: SecretRefId[]; options: CredentialOption[] };

export type SessionRequest = { signal: AbortSignal; headers?: Record<string, string> };

// Bind a request to the session that presented its form, including across tab changes.
export function sessionRequest(signal: AbortSignal, sessionTag?: string): SessionRequest {
  return sessionTag ? { signal, headers: { 'TrogonAI-Session': sessionTag } } : { signal };
}

export const sessionFetch: typeof fetch = async (url, init) => {
  const response = await fetch(url, {
    ...init,
    credentials: 'same-origin',
    mode: 'same-origin',
    redirect: 'error',
    cache: 'no-store',
  });
  if (response.status === 409 && response.headers.get('TrogonAI-Session') === 'mismatch') {
    throw new ConnectError('Session changed', Code.Unauthenticated);
  }
  return response;
};

const transport = createConnectTransport({
  baseUrl: window.location.origin,
  useBinaryFormat: true,
  fetch: sessionFetch,
  defaultTimeoutMs: 15_000,
});
const directory = createClient(ProviderCredentialService, transport);
const enrollment = createClient(ProviderEnrollmentService, transport);
const connections = createClient(ProviderConnectionStatusService, transport);
const registrations = createClient(ProviderRegistrationService, transport);
const revocations = createClient(ProviderRevocationService, transport);
const sessions = createClient(ProviderSessionService, transport);
const validations = createClient(ProviderValidationService, transport);
const activations = createClient(ProviderActivationService, transport);

export type ConnectionStatus = { lifecycle: 'Pending' | 'Active' | 'Revoked'; revision: bigint };
export type Registration = Readonly<
  Pick<RegisterConnectionRequest, 'parentNodeId' | 'connectionId' | 'commandId' | 'servedModel'> & {
    secretRef: SecretRefId;
  }
>;
export type RegistrationReceipt = Pick<RegisterConnectionResponse, 'bindingId' | 'revision' | 'servedModel'>;
export type Revocation = Readonly<
  Pick<RevokeConnectionRequest, 'parentNodeId' | 'connectionId' | 'expectedRevision' | 'commandId'>
>;
export type Validation = Readonly<
  Pick<ValidateConnectionRequest, 'parentNodeId' | 'connectionId' | 'expectedRevision' | 'commandId'>
>;
export type Activation = Readonly<
  Pick<ActivateConnectionRequest, 'parentNodeId' | 'connectionId' | 'expectedRevision' | 'commandId' | 'validationId'>
>;
export type ValidationReceipt = Omit<Activation, 'commandId'>;

export type SessionAnswer = Pick<RunSessionTurnResponse, 'model' | 'text'>;
type SessionTurn = Pick<
  RunSessionTurnRequest,
  'parentNodeId' | 'connectionId' | 'expectedRevision' | 'turnId' | 'prompt'
>;

export const promptByteLimit = 3072;

export function validPrompt(prompt: string) {
  return !!prompt.trim() && !/\p{Cs}/u.test(prompt) && new TextEncoder().encode(prompt).length <= promptByteLimit;
}

export async function runSessionTurn(turn: SessionTurn, request: SessionRequest): Promise<SessionAnswer> {
  const reply = await sessions.runSessionTurn(turn, { ...request, timeoutMs: 75_000 });
  const { model, text } = reply;
  const encoder = new TextEncoder();
  if (
    reply.parentNodeId !== turn.parentNodeId ||
    reply.connectionId !== turn.connectionId ||
    reply.expectedRevision !== turn.expectedRevision ||
    reply.turnId !== turn.turnId ||
    !/^[a-zA-Z0-9_-]+\/[^/\s\p{Cc}\p{Cf}]+$/u.test(model) ||
    encoder.encode(model).length > 512 ||
    !text.trim() ||
    encoder.encode(text).length > 65536
  ) {
    throw new ConnectError('Invalid Session answer', Code.DataLoss);
  }
  return { model, text };
}

export function validRevision(revision: bigint) {
  return typeof revision === 'bigint' && revision > 0n && revision <= 0xffff_ffff_ffff_ffffn;
}

type CommandScope = Pick<Validation, 'parentNodeId' | 'connectionId' | 'commandId'>;

function matchesCommand(command: CommandScope, reply: CommandScope): boolean {
  return (
    reply.parentNodeId === command.parentNodeId &&
    reply.connectionId === command.connectionId &&
    reply.commandId === command.commandId
  );
}

export async function validateConnection(command: Validation, request: SessionRequest): Promise<ValidationReceipt> {
  const reply = await validations.validateConnection(command, { ...request, timeoutMs: 45_000 });
  if (
    !matchesCommand(command, reply) ||
    reply.revision !== command.expectedRevision ||
    !/^[0-9a-f]{64}$/.test(reply.validationId)
  ) {
    throw new ConnectError('Invalid validation receipt', Code.DataLoss);
  }
  return {
    parentNodeId: reply.parentNodeId,
    connectionId: reply.connectionId,
    expectedRevision: reply.revision,
    validationId: reply.validationId,
  };
}

export async function activateConnection(command: Activation, request: SessionRequest): Promise<bigint> {
  const reply = await activations.activateConnection(command, { ...request, timeoutMs: 45_000 });
  if (
    !matchesCommand(command, reply) ||
    reply.validationId !== command.validationId ||
    !validRevision(reply.revision) ||
    reply.revision <= command.expectedRevision
  ) {
    throw new ConnectError('Invalid activation receipt', Code.DataLoss);
  }
  return reply.revision;
}

export function invalidConnectionToken(value: string): boolean {
  return new TextEncoder().encode(value).length > 256 || /[\s\p{Cc}\p{Cs}.*>]/u.test(value);
}

export function validDatedModel(model: string): boolean {
  if (model.length > 256) return false;
  const date = /^[A-Za-z0-9._-]+-(\d{4}-\d{2}-\d{2})$/.exec(model)?.[1];
  if (!date || date.startsWith('0000')) return false;
  const timestamp = Date.parse(date);
  return Number.isFinite(timestamp) && new Date(timestamp).toISOString().slice(0, 10) === date;
}

export async function registerConnection(command: Registration, request: SessionRequest): Promise<RegistrationReceipt> {
  const reply = await registrations.registerConnection(command, { ...request, timeoutMs: 45_000 });
  const { bindingId, revision, servedModel } = reply;
  if (
    !matchesCommand(command, reply) ||
    servedModel !== command.servedModel ||
    !bindingId ||
    invalidConnectionToken(bindingId) ||
    !validRevision(revision)
  ) {
    throw new ConnectError('Invalid registration receipt', Code.DataLoss);
  }
  return { bindingId, revision, servedModel };
}

export async function revokeConnection(command: Revocation, request: SessionRequest): Promise<ConnectionStatus> {
  const reply = await revocations.revokeConnection(command, { ...request, timeoutMs: 45_000 });
  if (!matchesCommand(command, reply) || !validRevision(reply.revision) || reply.revision <= command.expectedRevision) {
    throw new ConnectError('Invalid revocation receipt', Code.DataLoss);
  }
  return { lifecycle: 'Revoked', revision: reply.revision };
}

export async function readConnectionStatus(
  parentNodeId: string,
  connectionId: string,
  request: SessionRequest,
): Promise<ConnectionStatus> {
  const reply = await connections.getConnectionStatus({ parentNodeId, connectionId }, request);
  const { revision, lifecycle } = reply;
  if (reply.parentNodeId !== parentNodeId || reply.connectionId !== connectionId || !validRevision(revision)) {
    throw new ConnectError('Invalid connection status', Code.DataLoss);
  }
  switch (lifecycle) {
    case ProviderConnectionLifecycle.PENDING:
      return { lifecycle: 'Pending', revision };
    case ProviderConnectionLifecycle.ACTIVE:
      return { lifecycle: 'Active', revision };
    case ProviderConnectionLifecycle.REVOKED:
      return { lifecycle: 'Revoked', revision };
    default:
      throw new ConnectError('Unknown connection lifecycle', Code.DataLoss);
  }
}

export async function enrollReference(
  parentNodeId: string,
  secretRef: SecretRefId,
  request: SessionRequest,
): Promise<void> {
  const reply = await enrollment.enrollApprovedCredential(
    { parentNodeId, secretRef },
    { ...request, timeoutMs: 45_000 },
  );
  if (reply.secretRef !== secretRef) throw new ConnectError('Enrollment reference mismatch', Code.DataLoss);
}

export async function listReferences(
  parentNodeId: string,
  { providerId, baseUrl }: ProviderScope,
  request: SessionRequest,
): Promise<CredentialDirectory> {
  const { secretRefs, credentialOptions } = await directory.listEligibleCredentials(
    { parentNodeId, providerId, baseUrl },
    request,
  );
  const references = new Set<SecretRefId>();
  for (const value of secretRefs) {
    const id = parseSecretRefId(value);
    if (!id || references.has(id)) throw new ConnectError('Invalid reference list', Code.DataLoss);
    references.add(id);
  }
  const options: CredentialOption[] = [];
  const seen = new Set<SecretRefId>();
  if (providerId === 'bedrock') {
    for (const option of credentialOptions) {
      const secretRef = parseSecretRefId(option.secretRef);
      const { displayName, connectionId, servedModel } = option;
      if (
        !secretRef ||
        seen.has(secretRef) ||
        !displayName.trim() ||
        new TextEncoder().encode(displayName).length > 256 ||
        /[\p{Cc}\p{Cf}]/u.test(displayName) ||
        !connectionId ||
        invalidConnectionToken(connectionId) ||
        !/^[a-zA-Z0-9._:-]{1,256}$/.test(servedModel)
      ) {
        throw new ConnectError('Invalid credential option', Code.DataLoss);
      }
      seen.add(secretRef);
      options.push({ secretRef, displayName, connectionId, servedModel });
    }
  }
  return { references: Array.from(references), options };
}

export async function signOut(): Promise<void> {
  const response = await sessionFetch('/auth/logout', { method: 'POST', signal: AbortSignal.timeout(15_000) });
  if (response.status !== 204) throw new Error('Sign-out could not be confirmed.');
}
