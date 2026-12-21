import type { ItemKind, UseFailureReason, UseKind, WriteAbortReason } from './types';

/*
 * Domain facts only. No secret value, PAN, security code or profile field value
 * ever appears on an event: profiles are named by `profileId`, secrets by ref.
 */

export type VaultEvent =
  | {
      readonly type: 'AgentVaultOpened';
      readonly vaultId: string;
      readonly projectId: string;
      readonly ownerPrincipalId: string;
    }
  | {
      readonly type: 'VaultItemAdmitted';
      readonly vaultId: string;
      readonly itemId: string;
      readonly itemKind: ItemKind;
      readonly variableName?: string;
    }
  | { readonly type: 'VaultItemReleased'; readonly vaultId: string; readonly itemId: string }
  | { readonly type: 'AgentVaultClosed'; readonly vaultId: string };

export type ItemEvent =
  | {
      readonly type: 'LoginReserved';
      readonly itemId: string;
      readonly vaultId: string;
      readonly profileId: string;
      readonly websites: readonly string[];
    }
  | {
      readonly type: 'PaymentCardReserved';
      readonly itemId: string;
      readonly vaultId: string;
      readonly profileId: string;
    }
  | { readonly type: 'ContactReserved'; readonly itemId: string; readonly vaultId: string; readonly profileId: string }
  | {
      readonly type: 'EnvironmentSecretReserved';
      readonly itemId: string;
      readonly vaultId: string;
      readonly variableName: string;
      readonly label: string;
    }
  | {
      readonly type: 'VaultItemSecretStored';
      readonly itemId: string;
      readonly secretRef: string;
      readonly secretVersion: number;
    }
  | {
      readonly type: 'VaultItemSecretReplaced';
      readonly itemId: string;
      readonly secretRef: string;
      readonly secretVersion: number;
    }
  | {
      readonly type: 'PaymentCardTokenized';
      readonly itemId: string;
      readonly processorTokenRef: string;
      readonly lastFour: string;
      readonly expiryMonth: number;
      readonly expiryYear: number;
    }
  | { readonly type: 'PaymentCardVerified'; readonly itemId: string; readonly processorTokenRef: string }
  | { readonly type: 'PaymentCardRejected'; readonly itemId: string; readonly reason: string }
  | { readonly type: 'VaultItemActivated'; readonly itemId: string }
  | { readonly type: 'VaultItemHintRevised'; readonly itemId: string; readonly usageHint: string }
  | { readonly type: 'VaultItemDisabled'; readonly itemId: string }
  | { readonly type: 'VaultItemEnabled'; readonly itemId: string }
  | { readonly type: 'VaultItemWriteAborted'; readonly itemId: string; readonly reason: WriteAbortReason }
  | { readonly type: 'VaultItemDestructionScheduled'; readonly itemId: string }
  | { readonly type: 'VaultItemDestroyed'; readonly itemId: string };

export type GrantEvent =
  | {
      readonly type: 'VaultUseGranted';
      readonly grantId: string;
      readonly vaultId: string;
      readonly itemId: string;
      readonly agentId: string;
      readonly useKind: UseKind;
    }
  | { readonly type: 'VaultUseGrantRevoked'; readonly grantId: string };

export type AttemptEvent =
  | {
      readonly type: 'VaultUseAttemptStarted';
      readonly attemptId: string;
      readonly grantId: string;
      readonly itemId: string;
      readonly sessionId: string;
      readonly useKind: UseKind;
      readonly submit?: boolean;
    }
  | { readonly type: 'LoginSignedIn'; readonly attemptId: string; readonly itemId: string; readonly website: string }
  | {
      readonly type: 'LoginSignInFailed';
      readonly attemptId: string;
      readonly itemId: string;
      readonly reason: UseFailureReason;
    }
  | {
      readonly type: 'EnvironmentSecretBound';
      readonly attemptId: string;
      readonly itemId: string;
      readonly variableName: string;
      readonly leaseId: string;
    }
  | {
      readonly type: 'EnvironmentSecretBindFailed';
      readonly attemptId: string;
      readonly itemId: string;
      readonly reason: UseFailureReason;
    }
  | { readonly type: 'ContactFilled'; readonly attemptId: string; readonly itemId: string }
  | {
      readonly type: 'ContactFillFailed';
      readonly attemptId: string;
      readonly itemId: string;
      readonly reason: UseFailureReason;
    }
  | {
      readonly type: 'PaymentCardCharged';
      readonly attemptId: string;
      readonly itemId: string;
      readonly processorChargeRef: string;
      readonly amount: number;
      readonly currency: string;
    }
  | {
      readonly type: 'PaymentCardChargeFailed';
      readonly attemptId: string;
      readonly itemId: string;
      readonly reason: UseFailureReason;
    };

export type AgentVaultEvent = VaultEvent | ItemEvent | GrantEvent | AttemptEvent;

export type StreamName = 'vault' | 'item' | 'grant' | 'attempt';

export interface StoredEvent<E extends AgentVaultEvent = AgentVaultEvent> {
  readonly stream: StreamName;
  readonly streamId: string;
  readonly revision: number;
  readonly sequence: number;
  readonly event: E;
  readonly occurredAt: Date;
  readonly actor: string;
}
