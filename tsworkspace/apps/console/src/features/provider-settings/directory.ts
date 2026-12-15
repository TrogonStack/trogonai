import { Code, ConnectError, createClient } from '@connectrpc/connect';
import { createConnectTransport } from '@connectrpc/connect-web';
import {
  ProviderConnectionLifecycle,
  ProviderConnectionStatusService,
  ProviderCredentialService,
  ProviderEnrollmentService,
  ProviderRegistrationService,
  ProviderRevocationService,
  type RegisterConnectionRequest,
  type RegisterConnectionResponse,
  type RevokeConnectionRequest,
} from '@trogonai/proto';

import { parseSecretRefId, type SecretRefId } from '@/features/secrets/domain/secret-ref';

export const openAI = { providerId: 'openai', baseUrl: 'https://api.openai.com/v1' } as const;

const sessionFetch: typeof fetch = (url, init) =>
  fetch(url, { ...init, credentials: 'same-origin', mode: 'same-origin', redirect: 'error', cache: 'no-store' });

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

function validRevision(revision: bigint) {
  return typeof revision === 'bigint' && revision > 0n && revision <= 0xffff_ffff_ffff_ffffn;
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

export async function registerConnection(command: Registration, signal: AbortSignal): Promise<RegistrationReceipt> {
  const reply = await registrations.registerConnection(command, { signal, timeoutMs: 45_000 });
  const { bindingId, revision, servedModel } = reply;
  if (
    reply.parentNodeId !== command.parentNodeId ||
    reply.connectionId !== command.connectionId ||
    reply.commandId !== command.commandId ||
    servedModel !== command.servedModel ||
    !bindingId ||
    invalidConnectionToken(bindingId) ||
    !validRevision(revision)
  ) {
    throw new ConnectError('Invalid registration receipt', Code.DataLoss);
  }
  return { bindingId, revision, servedModel };
}

export async function revokeConnection(command: Revocation, signal: AbortSignal): Promise<ConnectionStatus> {
  const reply = await revocations.revokeConnection(command, { signal, timeoutMs: 45_000 });
  if (
    reply.parentNodeId !== command.parentNodeId ||
    reply.connectionId !== command.connectionId ||
    reply.commandId !== command.commandId ||
    !validRevision(reply.revision) ||
    reply.revision <= command.expectedRevision
  ) {
    throw new ConnectError('Invalid revocation receipt', Code.DataLoss);
  }
  return { lifecycle: 'Revoked', revision: reply.revision };
}

export async function readConnectionStatus(
  parentNodeId: string,
  connectionId: string,
  signal: AbortSignal,
): Promise<ConnectionStatus> {
  const reply = await connections.getConnectionStatus({ parentNodeId, connectionId }, { signal });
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
  signal: AbortSignal,
): Promise<void> {
  const reply = await enrollment.enrollApprovedCredential({ parentNodeId, secretRef }, { signal, timeoutMs: 45_000 });
  if (reply.secretRef !== secretRef) throw new ConnectError('Enrollment reference mismatch', Code.DataLoss);
}

export async function listReferences(parentNodeId: string, signal: AbortSignal): Promise<SecretRefId[]> {
  const { secretRefs } = await directory.listEligibleCredentials({ parentNodeId, ...openAI }, { signal });
  const references = new Set<SecretRefId>();
  for (const value of secretRefs) {
    const id = parseSecretRefId(value);
    if (!id || references.has(id)) throw new ConnectError('Invalid reference list', Code.DataLoss);
    references.add(id);
  }
  return Array.from(references);
}

export async function signOut(): Promise<void> {
  const response = await sessionFetch('/auth/logout', { method: 'POST', signal: AbortSignal.timeout(15_000) });
  if (response.status !== 204) throw new Error('Sign-out could not be confirmed.');
}
