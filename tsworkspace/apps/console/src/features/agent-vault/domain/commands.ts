import type { Caller, ItemKind, UseFailureReason, UseKind, WriteAbortReason } from './types';

/*
 * Domain commands never carry plaintext. A password, secret value or card number
 * reaches the Secret Store or the Card Capture Processor, and the command that
 * follows names only the ref, version or capture the store returned.
 */

export type VaultCommand =
  | { readonly type: 'OpenAgentVault'; readonly vaultId: string; readonly projectId: string; readonly caller: Caller }
  | {
      readonly type: 'AdmitVaultItem';
      readonly vaultId: string;
      readonly itemId: string;
      readonly itemKind: ItemKind;
      readonly variableName?: string;
      readonly caller: Caller;
    }
  | { readonly type: 'ReleaseVaultItem'; readonly vaultId: string; readonly itemId: string }
  | { readonly type: 'CloseAgentVault'; readonly vaultId: string; readonly caller: Caller };

/** Evidence the service read from other streams (ADR 0116 section 5). */
export interface ReserveEvidence {
  readonly admitted: boolean;
  readonly callerIsOwner: boolean;
}

export type ItemCommand =
  | {
      readonly type: 'AddLogin';
      readonly itemId: string;
      readonly vaultId: string;
      readonly profileId: string;
      readonly websites: readonly string[];
      readonly usageHint: string;
      readonly evidence: ReserveEvidence;
    }
  | {
      readonly type: 'AddPaymentCard';
      readonly itemId: string;
      readonly vaultId: string;
      readonly profileId: string;
      readonly usageHint: string;
      readonly evidence: ReserveEvidence;
    }
  | {
      readonly type: 'AddContact';
      readonly itemId: string;
      readonly vaultId: string;
      readonly profileId: string;
      readonly usageHint: string;
      readonly evidence: ReserveEvidence;
    }
  | {
      readonly type: 'AddEnvironmentSecret';
      readonly itemId: string;
      readonly vaultId: string;
      readonly variableName: string;
      readonly label: string;
      readonly usageHint: string;
      readonly evidence: ReserveEvidence;
    }
  | {
      readonly type: 'StoreVaultItemSecret';
      readonly itemId: string;
      readonly outcome:
        | { readonly stored: true; readonly secretRef: string; readonly secretVersion: number }
        | { readonly stored: false; readonly reason: WriteAbortReason };
    }
  | {
      readonly type: 'TokenizePaymentCard';
      readonly itemId: string;
      readonly processorTokenRef: string;
      readonly lastFour: string;
      readonly expiryMonth: number;
      readonly expiryYear: number;
    }
  | {
      readonly type: 'RecordPaymentCardVerification';
      readonly itemId: string;
      readonly outcome: { readonly valid: true } | { readonly valid: false; readonly reason: string };
    }
  | { readonly type: 'ActivateVaultItem'; readonly itemId: string }
  | {
      readonly type: 'ReplaceVaultItemSecret';
      readonly itemId: string;
      readonly secretRef: string;
      readonly secretVersion: number;
      readonly callerIsOwner: boolean;
      /** A replaced card is re-captured, so its display facts change with the token. */
      readonly card?: {
        readonly processorTokenRef: string;
        readonly lastFour: string;
        readonly expiryMonth: number;
        readonly expiryYear: number;
      };
    }
  | {
      readonly type: 'ReviseVaultItemHint';
      readonly itemId: string;
      readonly usageHint: string;
      readonly callerIsOwner: boolean;
    }
  | { readonly type: 'DisableVaultItem'; readonly itemId: string; readonly callerIsOwner: boolean }
  | { readonly type: 'EnableVaultItem'; readonly itemId: string; readonly callerIsOwner: boolean }
  | { readonly type: 'DestroyVaultItem'; readonly itemId: string; readonly callerIsOwner: boolean }
  | { readonly type: 'CompleteVaultItemDestruction'; readonly itemId: string };

export interface GrantEvidence {
  readonly callerIsOwner: boolean;
  readonly vaultOpen: boolean;
  readonly itemKind: ItemKind;
  readonly itemActive: boolean;
}

export type GrantCommand =
  | {
      readonly type: 'GrantVaultUse';
      readonly grantId: string;
      readonly vaultId: string;
      readonly itemId: string;
      readonly agentId: string;
      readonly useKind: UseKind;
      readonly evidence: GrantEvidence;
    }
  | {
      readonly type: 'RevokeVaultUseGrant';
      readonly grantId: string;
      readonly callerIsOwner: boolean;
      readonly callerIsAdministrator: boolean;
    };

export interface UseEvidence {
  readonly grant:
    | {
        readonly grantId: string;
        readonly live: boolean;
        readonly agentId: string;
        readonly itemId: string;
        readonly useKind: UseKind;
      }
    | undefined;
  readonly itemActive: boolean;
  readonly itemKind: ItemKind;
  readonly vaultOpen: boolean;
}

export type UseResult<Success> =
  | ({ readonly ok: true } & Success)
  | { readonly ok: false; readonly reason: UseFailureReason };

export type AttemptCommand =
  | {
      readonly type: 'RequestVaultItemUse';
      readonly attemptId: string;
      readonly sessionId: string;
      readonly agentId: string;
      readonly itemId: string;
      readonly useKind: UseKind;
      /** Whether the worker submits the form after filling it. Only a contact fill may ask. */
      readonly submit?: boolean;
      readonly evidence: UseEvidence;
    }
  | {
      readonly type: 'CompleteLoginSignIn';
      readonly attemptId: string;
      readonly result: UseResult<{ readonly website: string }>;
    }
  | {
      readonly type: 'CompleteEnvironmentSecretBind';
      readonly attemptId: string;
      readonly result: UseResult<{ readonly variableName: string; readonly leaseId: string }>;
    }
  | { readonly type: 'CompleteContactFill'; readonly attemptId: string; readonly result: UseResult<object> }
  | {
      readonly type: 'CompletePaymentCardCharge';
      readonly attemptId: string;
      readonly result: UseResult<{
        readonly processorChargeRef: string;
        readonly amount: number;
        readonly currency: string;
      }>;
    };
