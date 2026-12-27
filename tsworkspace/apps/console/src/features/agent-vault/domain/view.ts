import type { AttemptState } from './attempt';
import type { StreamName } from './events';
import type { GrantState } from './grant';
import type { ItemState } from './item';
import { profileFields, type Profile } from './profile';
import type { ItemKind, ItemLifecycle, UseFailureReason, UseKind, WriteAbortReason } from './types';
import type { VaultState } from './vault';

/*
 * Read models. They carry refs, versions, last four and expiry. They never carry
 * a secret value, a card number or a security code.
 */

export type VaultTab = 'all' | ItemKind;

export const vaultTabs: readonly VaultTab[] = ['all', 'login', 'payment_card', 'contact', 'environment_secret'];

export const vaultTabLabels: Record<VaultTab, string> = {
  all: 'All',
  login: 'Logins',
  payment_card: 'Payments',
  contact: 'Contact info',
  environment_secret: 'Env secrets',
};

export interface VaultItemListEntry {
  readonly itemId: string;
  readonly kind: ItemKind;
  readonly lifecycle: ItemLifecycle;
  readonly label: string;
  readonly secondary: string;
  readonly usageHint: string;
  readonly websites: readonly string[];
  readonly variableName?: string;
  readonly lastFour?: string;
  readonly expiryMonth?: number;
  readonly expiryYear?: number;
  /** Absent only when the service has no stamp for the item. */
  readonly createdAt?: Date;
}

export interface VaultItemDetail extends VaultItemListEntry {
  readonly profile: readonly { readonly label: string; readonly value: string }[];
  readonly secretRef?: string;
  readonly secretVersion?: number;
  readonly processorTokenRef?: string;
  readonly abortReason?: WriteAbortReason;
  readonly cardRejection?: string;
  /** The latest card replacement, absent when none is pending or the last one switched the card. */
  readonly replacement?: CardReplacement;
  readonly updatedAt?: Date;
}

/** A replacement card is verified with the processor before it takes over; a failed one leaves the card in use. */
export type CardReplacement =
  | { readonly status: 'in_progress' }
  | { readonly status: 'failed'; readonly reason: string };

export interface VaultUseGrantEntry {
  readonly grantId: string;
  readonly itemId: string;
  readonly itemLabel: string;
  readonly agentId: string;
  readonly agentName: string;
  readonly useKind: UseKind;
  readonly live: boolean;
  readonly grantedAt?: Date;
  readonly revokedAt?: Date;
}

export interface VaultUseAttemptView {
  readonly attemptId: string;
  readonly itemId: string;
  /** The fake reports the grant and session; the service reports the agent instead. */
  readonly grantId?: string;
  readonly sessionId?: string;
  readonly agentId?: string;
  readonly agentName?: string;
  readonly useKind: UseKind;
  readonly status: 'started' | 'succeeded' | 'failed';
  readonly reason?: UseFailureReason;
  /** What happened, without a value: the website, the variable, the amount. */
  readonly detail: string;
  /** The agent asked the worker to submit the form after filling it. */
  readonly submit?: boolean;
  readonly startedAt: Date;
  readonly completedAt?: Date;
}

/** One fact of a vault, newest first. It names ids and enums, never a label or a value. */
export interface VaultHistoryEntry {
  readonly position: number;
  /** The event name, for example `LoginReserved`. */
  readonly kind: string;
  readonly stream: StreamName;
  readonly occurredAt?: Date;
  readonly itemId?: string;
  readonly grantId?: string;
  readonly attemptId?: string;
  readonly agentId?: string;
  readonly useKind?: string;
  readonly reason?: string;
  readonly submit?: boolean;
}

export interface VaultHistoryPage {
  readonly entries: readonly VaultHistoryEntry[];
  /** Absent on the last page. */
  readonly nextPageToken?: string;
}

export interface AgentVaultSummary {
  readonly vaultId: string;
  readonly projectId: string;
  readonly ownerPrincipalId: string;
  readonly open: boolean;
  readonly counts: Readonly<Record<VaultTab, number>>;
}

function formatExpiry(month: number, year: number): string {
  return `${String(month).padStart(2, '0')}/${String(year % 100).padStart(2, '0')}`;
}

export function toListEntry(item: ItemState, profile: Profile | undefined, createdAt: Date): VaultItemListEntry {
  const base = {
    itemId: item.itemId,
    kind: item.kind,
    lifecycle: item.lifecycle,
    usageHint: item.usageHint,
    websites: item.websites,
    createdAt,
  };
  switch (item.kind) {
    case 'login':
      return {
        ...base,
        label: item.websites[0] ?? 'Login',
        secondary: profile?.kind === 'login' ? profile.username : '',
      };
    case 'payment_card': {
      const nickname = profile?.kind === 'payment_card' ? profile.nickname.trim() : '';
      const { lastFour, expiryMonth, expiryYear } = item.card ?? {};
      const hasCard = lastFour !== undefined && expiryMonth !== undefined && expiryYear !== undefined;
      return {
        ...base,
        label: nickname !== '' ? nickname : lastFour ? `Card ending ${lastFour}` : 'Card',
        secondary: hasCard ? `Ending ${lastFour}, expires ${formatExpiry(expiryMonth, expiryYear)}` : '',
        ...(lastFour === undefined ? {} : { lastFour }),
        ...(expiryMonth === undefined ? {} : { expiryMonth }),
        ...(expiryYear === undefined ? {} : { expiryYear }),
      };
    }
    case 'contact': {
      const name = profile?.kind === 'contact' ? profile.name.trim() : '';
      const email = profile?.kind === 'contact' ? profile.email.trim() : '';
      return { ...base, label: name !== '' ? name : 'Contact', secondary: email };
    }
    case 'environment_secret': {
      const label = item.label?.trim() ?? '';
      return {
        ...base,
        label: label !== '' ? label : (item.variableName ?? 'Environment secret'),
        secondary: item.variableName ?? '',
        ...(item.variableName === undefined ? {} : { variableName: item.variableName }),
      };
    }
  }
}

export function toDetail(
  item: ItemState,
  profile: Profile | undefined,
  createdAt: Date,
  updatedAt: Date,
): VaultItemDetail {
  return {
    ...toListEntry(item, profile, createdAt),
    profile: profileFields(profile),
    updatedAt,
    ...(item.secretRef === undefined ? {} : { secretRef: item.secretRef }),
    ...(item.secretVersion === undefined ? {} : { secretVersion: item.secretVersion }),
    ...(item.card?.processorTokenRef === undefined ? {} : { processorTokenRef: item.card.processorTokenRef }),
    ...(item.abortReason === undefined ? {} : { abortReason: item.abortReason }),
    ...(item.card?.rejection === undefined ? {} : { cardRejection: item.card.rejection }),
  };
}

export function toGrantEntry(
  grant: GrantState,
  itemLabel: string,
  agentName: string,
  grantedAt: Date,
  revokedAt?: Date,
): VaultUseGrantEntry {
  return {
    grantId: grant.grantId,
    itemId: grant.itemId,
    itemLabel,
    agentId: grant.agentId,
    agentName,
    useKind: grant.useKind,
    live: grant.live,
    grantedAt,
    ...(revokedAt === undefined ? {} : { revokedAt }),
  };
}

function attemptDetail(attempt: AttemptState): string {
  if (attempt.outcome?.status !== 'succeeded') return '';
  switch (attempt.useKind) {
    case 'login_sign_in':
      return attempt.website ? `Signed in to ${attempt.website}` : 'Signed in';
    case 'environment_bind':
      return attempt.variableName ? `Bound ${attempt.variableName} to lease ${attempt.leaseId ?? ''}`.trim() : 'Bound';
    case 'contact_fill':
      return attempt.submit === true ? 'Contact form filled and submitted' : 'Contact form filled';
    case 'card_charge':
      return attempt.amount === undefined
        ? 'Charged'
        : `Charged ${(attempt.amount / 100).toFixed(2)} ${attempt.currency ?? ''}`.trim();
  }
}

export function toAttemptView(attempt: AttemptState, startedAt: Date, completedAt?: Date): VaultUseAttemptView {
  const { outcome } = attempt;
  return {
    attemptId: attempt.attemptId,
    itemId: attempt.itemId,
    grantId: attempt.grantId,
    sessionId: attempt.sessionId,
    useKind: attempt.useKind,
    status: outcome ? outcome.status : 'started',
    ...(outcome?.status === 'failed' ? { reason: outcome.reason } : {}),
    detail: attemptDetail(attempt),
    ...(attempt.submit === true ? { submit: true } : {}),
    startedAt,
    ...(completedAt === undefined ? {} : { completedAt }),
  };
}

export function tabCounts(entries: readonly VaultItemListEntry[]): Readonly<Record<VaultTab, number>> {
  const counts: Record<VaultTab, number> = {
    all: entries.length,
    login: 0,
    payment_card: 0,
    contact: 0,
    environment_secret: 0,
  };
  for (const entry of entries) counts[entry.kind] += 1;
  return counts;
}

export function toSummary(vault: VaultState, entries: readonly VaultItemListEntry[]): AgentVaultSummary {
  return {
    vaultId: vault.vaultId,
    projectId: vault.projectId,
    ownerPrincipalId: vault.ownerPrincipalId,
    open: vault.open,
    counts: tabCounts(entries),
  };
}

export function matchesSearch(entry: VaultItemListEntry, search: string): boolean {
  const needle = search.trim().toLowerCase();
  if (needle === '') return true;
  return [entry.label, entry.secondary, entry.usageHint, entry.variableName ?? '', ...entry.websites]
    .join(' ')
    .toLowerCase()
    .includes(needle);
}

export function filterEntries(entries: readonly VaultItemListEntry[], tab: VaultTab, search: string) {
  return entries.filter((entry) => (tab === 'all' || entry.kind === tab) && matchesSearch(entry, search));
}
