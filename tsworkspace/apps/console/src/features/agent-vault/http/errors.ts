import { AgentVaultFault, AgentVaultServiceError, type AgentVaultFaultReason } from '../domain/faults';
import { rpcCode, type BridgeError } from './wire';

/** The service's reason codes, as the screens' fault reasons name them. */
const serviceReasons: Readonly<Record<string, AgentVaultFaultReason>> = {
  NOT_FOUND: 'NOT_FOUND',
  VAULT_NOT_FOUND: 'NOT_FOUND',
  ITEM_NOT_FOUND: 'NOT_FOUND',
  ATTEMPT_NOT_FOUND: 'NOT_FOUND',
  NOT_VAULT_OWNER: 'NOT_VAULT_OWNER',
  PRINCIPAL_UNAUTHORIZED: 'NOT_PERMITTED',
  SIGNED_OUT: 'SIGNED_OUT',
  VAULT_ALREADY_OPEN: 'VAULT_ALREADY_OPEN',
  VAULT_NOT_OPEN: 'VAULT_NOT_OPEN',
  VAULT_HAS_ITEMS: 'VAULT_HAS_LIVE_ITEMS',
  ITEM_ALREADY_ADMITTED: 'ITEM_ALREADY_ADMITTED',
  ITEM_NOT_ADMITTED: 'ITEM_NOT_ADMITTED',
  ITEM_NOT_IN_VAULT: 'ITEM_NOT_ADMITTED',
  VARIABLE_NAME_MISSING: 'VARIABLE_NAME_REQUIRED',
  VARIABLE_NAME_TAKEN: 'VARIABLE_NAME_TAKEN',
  ITEM_ALREADY_EXISTS: 'ITEM_ALREADY_RESERVED',
  ITEM_WRONG_LIFECYCLE: 'INVALID_LIFECYCLE',
  ITEM_NOT_ACTIVE: 'ITEM_NOT_ACTIVE',
  CARD_NOT_VERIFIED: 'CARD_NOT_VERIFIED',
  USE_KIND_MISMATCH: 'USE_KIND_MISMATCH',
  ITEM_KIND_MISMATCH: 'USE_KIND_MISMATCH',
  ITEM_WRONG_KIND: 'USE_KIND_MISMATCH',
  ATTEMPT_WRONG_USE_KIND: 'USE_KIND_MISMATCH',
  GRANT_ALREADY_LIVE: 'GRANT_ALREADY_LIVE',
  GRANT_NOT_LIVE: 'GRANT_NOT_ACTIVE',
  GRANT_MISMATCH: 'GRANT_NOT_ACTIVE',
  ATTEMPT_ALREADY_STARTED: 'ATTEMPT_EXISTS',
  ATTEMPT_ALREADY_COMPLETED: 'ATTEMPT_ALREADY_COMPLETED',
  CHARGE_REQUIRED: 'COMMAND_INVALID',
  CHARGE_NOT_APPLICABLE: 'COMMAND_INVALID',
  PORT_REJECTED: 'SECRET_STORE_UNAVAILABLE',
};

/** Reasons the service attaches to a code but the screens have no copy for fall back to the code. */
const codeReasons: Readonly<Record<number, AgentVaultFaultReason>> = {
  [rpcCode.invalidArgument]: 'COMMAND_INVALID',
  [rpcCode.notFound]: 'NOT_FOUND',
  [rpcCode.permissionDenied]: 'NOT_PERMITTED',
  [rpcCode.unauthenticated]: 'SIGNED_OUT',
};

/**
 * A refusal the screens already explain becomes an `AgentVaultFault`; anything
 * else, including an unreachable service, an overloaded one or a reason this
 * console does not know, becomes an `AgentVaultServiceError` that keeps the
 * service's reason code.
 */
export function toAgentVaultError({ code, reason, message }: BridgeError): Error {
  const mapped = serviceReasons[reason] ?? codeReasons[code];
  return mapped ? new AgentVaultFault(mapped) : new AgentVaultServiceError(reason, message);
}
