export type AgentVaultFaultReason =
  | 'COMMAND_INVALID'
  | 'NOT_FOUND'
  | 'NOT_VAULT_OWNER'
  | 'NOT_PERMITTED'
  | 'SIGNED_OUT'
  | 'VAULT_ALREADY_OPEN'
  | 'VAULT_NOT_OPEN'
  | 'VAULT_HAS_LIVE_ITEMS'
  | 'ITEM_ALREADY_ADMITTED'
  | 'ITEM_NOT_ADMITTED'
  | 'VARIABLE_NAME_REQUIRED'
  | 'VARIABLE_NAME_TAKEN'
  | 'LOGIN_NEEDS_WEBSITE'
  | 'ITEM_ALREADY_RESERVED'
  | 'INVALID_LIFECYCLE'
  | 'ITEM_NOT_ACTIVE'
  | 'ITEM_NOT_DISABLED'
  | 'CARD_NOT_VERIFIED'
  | 'NO_SECRET_MATERIAL'
  | 'USE_KIND_MISMATCH'
  | 'GRANT_ALREADY_LIVE'
  | 'GRANT_NOT_ACTIVE'
  | 'ATTEMPT_EXISTS'
  | 'ATTEMPT_ALREADY_COMPLETED'
  | 'CARD_REJECTED'
  | 'SECRET_STORE_UNAVAILABLE';

const messages: Record<AgentVaultFaultReason, string> = {
  COMMAND_INVALID: 'The command is malformed.',
  NOT_FOUND: 'The vault, item or grant does not exist.',
  NOT_VAULT_OWNER: 'Only the vault owner can do this.',
  NOT_PERMITTED: 'The caller is not permitted to do this.',
  SIGNED_OUT: 'Sign in to use the Agent Vault.',
  VAULT_ALREADY_OPEN: 'This person already has an open vault in the project.',
  VAULT_NOT_OPEN: 'The vault is not open.',
  VAULT_HAS_LIVE_ITEMS: 'The vault still holds items. Destroy every item before closing it.',
  ITEM_ALREADY_ADMITTED: 'The item is already in the vault.',
  ITEM_NOT_ADMITTED: 'The item is not in the vault.',
  VARIABLE_NAME_REQUIRED: 'An environment secret needs a variable name.',
  VARIABLE_NAME_TAKEN: 'A live environment secret already uses this variable name.',
  LOGIN_NEEDS_WEBSITE: 'A login must name at least one website.',
  ITEM_ALREADY_RESERVED: 'The item already exists.',
  INVALID_LIFECYCLE: 'The operation is not permitted in the current lifecycle of the item.',
  ITEM_NOT_ACTIVE: 'The item is not active.',
  ITEM_NOT_DISABLED: 'Disable the item before destroying it.',
  CARD_NOT_VERIFIED: 'The card has not been tokenized and verified.',
  NO_SECRET_MATERIAL: 'Contact items hold no secret material.',
  USE_KIND_MISMATCH: 'The use kind does not match the kind of the item.',
  GRANT_ALREADY_LIVE: 'This agent already holds a live grant for that use.',
  GRANT_NOT_ACTIVE: 'There is no live grant for this agent and use.',
  ATTEMPT_EXISTS: 'The attempt already exists.',
  ATTEMPT_ALREADY_COMPLETED: 'The attempt already has an outcome.',
  CARD_REJECTED: 'The card was rejected by the payment processor.',
  SECRET_STORE_UNAVAILABLE: 'The secret store could not accept the value.',
};

export class AgentVaultFault extends Error {
  readonly kind = 'domain' as const;

  constructor(
    readonly reason: AgentVaultFaultReason,
    readonly detail?: string,
  ) {
    super(detail ? `${messages[reason]} ${detail}` : messages[reason]);
    this.name = 'AgentVaultFault';
  }
}

export function isAgentVaultFault(error: unknown): error is AgentVaultFault {
  return error instanceof AgentVaultFault;
}

export type Decision<E> =
  | { readonly ok: true; readonly events: readonly E[] }
  | { readonly ok: false; readonly fault: AgentVaultFault };

export function decide<E>(run: () => readonly E[]): Decision<E> {
  try {
    return { ok: true, events: run() };
  } catch (error) {
    if (error instanceof AgentVaultFault) return { ok: false, fault: error };
    throw error;
  }
}

/**
 * A failure the Agent Vault service reported that no screen has copy for, or a
 * failure to reach it. `reason` is the service's reason code or a transport
 * code, never a value from a request.
 */
export class AgentVaultServiceError extends Error {
  readonly kind = 'service' as const;

  constructor(
    readonly reason: string,
    message: string,
  ) {
    super(message);
    this.name = 'AgentVaultServiceError';
  }
}

export function isAgentVaultServiceError(error: unknown): error is AgentVaultServiceError {
  return error instanceof AgentVaultServiceError;
}
