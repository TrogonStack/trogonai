import type { ProjectId } from '@/features/projects/domain/project-id';
import type { BridgeIdentitySource } from '@/lib/service-bridge';

import type { PostalAddress } from './domain/profile';
import type { ItemKind, UseKind } from './domain/types';
import type {
  AgentVaultSummary,
  VaultHistoryPage,
  VaultItemDetail,
  VaultItemListEntry,
  VaultUseAttemptView,
  VaultUseGrantEntry,
} from './domain/view';

/*
 * Inputs that carry plaintext. They exist only for the length of one call: the
 * client hands the value to the secret store or the card capture processor and
 * never copies it onto an event, a view or an error.
 */

export interface AddLoginInput {
  readonly websites: readonly string[];
  readonly username: string;
  readonly password: string;
  readonly usageHint: string;
}

export interface CardCaptureInput {
  readonly number: string;
  readonly expiryMonth: number;
  readonly expiryYear: number;
  readonly securityCode: string;
}

/** An opaque handle issued by the Card Capture Processor. It names a capture, not a card number. */
export interface CardCaptureHandle {
  readonly handle: string;
}

export interface AddPaymentCardInput {
  readonly capture: CardCaptureHandle;
  readonly cardholderName: string;
  readonly nickname: string;
  readonly billingAddress: string;
  readonly usageHint: string;
}

export interface AddContactInput {
  readonly name: string;
  readonly email: string;
  readonly phone: string;
  readonly address: PostalAddress;
  readonly usageHint: string;
}

export interface AddEnvironmentSecretInput {
  readonly variableName: string;
  readonly label: string;
  readonly secretValue: string;
  readonly usageHint: string;
}

export type ReplaceSecretInput =
  | { readonly itemId: string; readonly kind: 'secret'; readonly secret: string }
  | { readonly itemId: string; readonly kind: 'capture'; readonly capture: CardCaptureHandle };

export interface GrantUseInput {
  readonly itemId: string;
  readonly agentId: string;
  readonly useKind: UseKind;
}

export interface RequestUseInput {
  readonly agentId: string;
  readonly sessionId: string;
  readonly itemId: string;
  readonly useKind: UseKind;
  /** A contact fill only: submit the form after filling it. Defaults to false. */
  readonly submit?: boolean;
}

export interface AgentDirectoryEntry {
  readonly agentId: string;
  readonly name: string;
}

export interface AddedItem {
  readonly itemId: string;
  readonly kind: ItemKind;
}

/** The person the console acts as. `local-override` marks a fixed stand-in used in local development. */
export interface AgentVaultIdentity {
  readonly principalId: string;
  readonly source: BridgeIdentitySource;
}

export interface AgentVaultClient {
  /** The signed-in person. Rejects with a `SIGNED_OUT` fault when nobody is signed in. */
  whoAmI(): Promise<AgentVaultIdentity>;
  // Queries
  getVault(): Promise<AgentVaultSummary | undefined>;
  listItems(): Promise<readonly VaultItemListEntry[]>;
  getItem(itemId: string): Promise<VaultItemDetail | undefined>;
  /** `VaultUseGrantList`: every grant in the custody project, live or revoked. */
  listGrants(): Promise<readonly VaultUseGrantEntry[]>;
  listAttempts(itemId?: string): Promise<readonly VaultUseAttemptView[]>;
  listAgents(): Promise<readonly AgentDirectoryEntry[]>;
  /** One page of the vault's facts, newest first. Pass the previous page's `nextPageToken` for the next. */
  listHistory(pageToken?: string): Promise<VaultHistoryPage>;

  // Vault owner and administrator commands
  openVault(): Promise<AgentVaultSummary>;
  closeVault(): Promise<void>;
  captureCard(input: CardCaptureInput): Promise<CardCaptureHandle>;
  addLogin(input: AddLoginInput): Promise<AddedItem>;
  addPaymentCard(input: AddPaymentCardInput): Promise<AddedItem>;
  addContact(input: AddContactInput): Promise<AddedItem>;
  addEnvironmentSecret(input: AddEnvironmentSecretInput): Promise<AddedItem>;
  replaceSecret(input: ReplaceSecretInput): Promise<void>;
  reviseHint(itemId: string, usageHint: string): Promise<void>;
  disableItem(itemId: string): Promise<void>;
  enableItem(itemId: string): Promise<void>;
  destroyItem(itemId: string): Promise<void>;
  grantUse(input: GrantUseInput): Promise<VaultUseGrantEntry>;
  revokeGrant(grantId: string): Promise<void>;

  // Agent session command. The result never carries a value.
  requestUse(input: RequestUseInput): Promise<VaultUseAttemptView>;
}

export interface AgentVaultClients {
  forProject(projectId: ProjectId): AgentVaultClient;
}
