export type ItemKind = 'login' | 'payment_card' | 'contact' | 'environment_secret';

export type UseKind = 'login_sign_in' | 'environment_bind' | 'contact_fill' | 'card_charge';

export const itemKinds: readonly ItemKind[] = ['login', 'payment_card', 'contact', 'environment_secret'];

export const useKinds: readonly UseKind[] = ['login_sign_in', 'environment_bind', 'contact_fill', 'card_charge'];

/** ADR 0116 section 7: a grant's use kind is bound to its item's kind. */
export const useKindOf: Record<ItemKind, UseKind> = {
  login: 'login_sign_in',
  contact: 'contact_fill',
  environment_secret: 'environment_bind',
  payment_card: 'card_charge',
};

export type ItemLifecycle =
  | 'reserved'
  | 'secret_stored'
  | 'active'
  | 'disabled'
  | 'write_aborted'
  | 'destruction_scheduled'
  | 'destroyed';

export type CardStage = 'reserved' | 'tokenized' | 'verified' | 'rejected';

export type WriteAbortReason = 'secret_store_unavailable' | 'card_rejected' | 'card_capture_failed';

export type UseFailureReason =
  | 'item_unavailable'
  | 'grant_revoked'
  | 'credentials_rejected'
  | 'site_unreachable'
  | 'fill_incomplete'
  | 'lease_unavailable'
  | 'card_declined'
  | 'processor_unavailable'
  | 'secret_unavailable';

/** The failure reasons the service's `AttemptView.failure_reason` names. */
export const useFailureReasons: readonly UseFailureReason[] = [
  'item_unavailable',
  'grant_revoked',
  'credentials_rejected',
  'site_unreachable',
  'fill_incomplete',
  'lease_unavailable',
  'card_declined',
  'processor_unavailable',
  'secret_unavailable',
];

/** Who issued a command. The console resolves this from the session, never from a form. */
export interface Caller {
  readonly principalId: string;
  readonly projectAdmin: boolean;
}

export const MAX_HINT_LENGTH = 280;

export function vaultIdFor(projectId: string, ownerPrincipalId: string): string {
  return `vault:${projectId}:${ownerPrincipalId}`;
}

export function grantIdFor(itemId: string, agentId: string, useKind: UseKind): string {
  return `grant:${itemId}:${agentId}:${useKind}`;
}
