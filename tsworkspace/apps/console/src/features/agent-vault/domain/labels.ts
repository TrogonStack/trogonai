import type { ItemKind, ItemLifecycle, UseFailureReason, UseKind, WriteAbortReason } from './types';

export const itemKindLabels: Record<ItemKind, string> = {
  login: 'Login',
  payment_card: 'Card',
  contact: 'Contact info',
  environment_secret: 'Environment secret',
};

export const useKindLabels: Record<UseKind, string> = {
  login_sign_in: 'Sign in',
  environment_bind: 'Bind as environment variable',
  contact_fill: 'Fill contact form',
  card_charge: 'Charge card',
};

export const lifecycleLabels: Record<ItemLifecycle, string> = {
  reserved: 'Saving',
  secret_stored: 'Saving',
  active: 'Active',
  disabled: 'Disabled',
  write_aborted: 'Save failed',
  destruction_scheduled: 'Destroying',
  destroyed: 'Destroyed',
};

export const useFailureLabels: Record<UseFailureReason, string> = {
  item_unavailable: 'The item was disabled or removed before the use reached the processor.',
  grant_revoked: 'The grant was revoked before the use reached the processor.',
  credentials_rejected: 'The website rejected the sign in.',
  site_unreachable: 'The website could not be reached.',
  fill_incomplete: 'The form could not be filled completely.',
  lease_unavailable: 'The sandbox could not bind the variable.',
  card_declined: 'The payment processor declined the charge.',
  processor_unavailable: 'The processor could not be reached.',
  secret_unavailable: 'The stored secret could not be read.',
};

export const writeAbortLabels: Record<WriteAbortReason, string> = {
  secret_store_unavailable: 'The secret store could not accept the value.',
  card_rejected: 'The payment processor rejected the card.',
  card_capture_failed: 'The card capture was not usable.',
};

/** Why the processor refused a replacement card; the previous card stays in use. */
export const replacementFailureLabels: Record<string, string> = {
  capture_refused: 'capture refused',
  card_declined: 'declined',
  card_inactive: 'inactive',
  card_expired: 'expired',
  card_unsupported: 'unsupported',
};
