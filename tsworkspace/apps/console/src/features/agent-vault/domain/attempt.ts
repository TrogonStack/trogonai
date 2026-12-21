import type { AttemptCommand } from './commands';
import type { AttemptEvent } from './events';
import { AgentVaultFault, decide, type Decision } from './faults';
import { useKindOf, type UseFailureReason, type UseKind } from './types';

export type AttemptOutcome =
  | { readonly status: 'succeeded' }
  | { readonly status: 'failed'; readonly reason: UseFailureReason };

export interface AttemptState {
  readonly attemptId: string;
  readonly grantId: string;
  readonly itemId: string;
  readonly sessionId: string;
  readonly useKind: UseKind;
  /** The worker was asked to submit the form after filling it. */
  readonly submit?: boolean;
  readonly outcome?: AttemptOutcome;
  /** Display facts of a success. Never a value that was filled or bound. */
  readonly website?: string;
  readonly variableName?: string;
  readonly leaseId?: string;
  readonly processorChargeRef?: string;
  readonly amount?: number;
  readonly currency?: string;
}

export function evolveAttempt(state: AttemptState | undefined, event: AttemptEvent): AttemptState | undefined {
  if (event.type === 'VaultUseAttemptStarted') {
    return {
      attemptId: event.attemptId,
      grantId: event.grantId,
      itemId: event.itemId,
      sessionId: event.sessionId,
      useKind: event.useKind,
      ...(event.submit === true ? { submit: true } : {}),
    };
  }
  if (!state) return state;
  switch (event.type) {
    case 'LoginSignedIn':
      return { ...state, outcome: { status: 'succeeded' }, website: event.website };
    case 'EnvironmentSecretBound':
      return { ...state, outcome: { status: 'succeeded' }, variableName: event.variableName, leaseId: event.leaseId };
    case 'ContactFilled':
      return { ...state, outcome: { status: 'succeeded' } };
    case 'PaymentCardCharged':
      return {
        ...state,
        outcome: { status: 'succeeded' },
        processorChargeRef: event.processorChargeRef,
        amount: event.amount,
        currency: event.currency,
      };
    case 'LoginSignInFailed':
    case 'EnvironmentSecretBindFailed':
    case 'ContactFillFailed':
    case 'PaymentCardChargeFailed':
      return { ...state, outcome: { status: 'failed', reason: event.reason } };
    default:
      return state;
  }
}

export function foldAttempt(events: readonly AttemptEvent[]): AttemptState | undefined {
  return events.reduce<AttemptState | undefined>(evolveAttempt, undefined);
}

function requireOpenAttempt(state: AttemptState | undefined, kind: UseKind): AttemptState {
  if (!state) throw new AgentVaultFault('NOT_FOUND', 'The attempt does not exist.');
  if (state.useKind !== kind) throw new AgentVaultFault('USE_KIND_MISMATCH');
  if (state.outcome) throw new AgentVaultFault('ATTEMPT_ALREADY_COMPLETED');
  return state;
}

export function decideAttempt(state: AttemptState | undefined, command: AttemptCommand): Decision<AttemptEvent> {
  return decide<AttemptEvent>(() => {
    switch (command.type) {
      case 'RequestVaultItemUse': {
        if (state) throw new AgentVaultFault('ATTEMPT_EXISTS');
        const { grant } = command.evidence;
        if (
          !grant ||
          !grant.live ||
          grant.agentId !== command.agentId ||
          grant.itemId !== command.itemId ||
          grant.useKind !== command.useKind
        ) {
          throw new AgentVaultFault('GRANT_NOT_ACTIVE');
        }
        if (!command.evidence.vaultOpen) throw new AgentVaultFault('VAULT_NOT_OPEN');
        if (!command.evidence.itemActive) throw new AgentVaultFault('ITEM_NOT_ACTIVE');
        if (useKindOf[command.evidence.itemKind] !== command.useKind) throw new AgentVaultFault('USE_KIND_MISMATCH');
        if (command.submit === true && command.useKind !== 'contact_fill') {
          throw new AgentVaultFault('COMMAND_INVALID', 'Only a contact fill can submit the form.');
        }
        return [
          {
            type: 'VaultUseAttemptStarted',
            attemptId: command.attemptId,
            grantId: grant.grantId,
            itemId: command.itemId,
            sessionId: command.sessionId,
            useKind: command.useKind,
            ...(command.submit === true ? { submit: true } : {}),
          },
        ];
      }
      case 'CompleteLoginSignIn': {
        const attempt = requireOpenAttempt(state, 'login_sign_in');
        const { result } = command;
        return [
          result.ok
            ? { type: 'LoginSignedIn', attemptId: attempt.attemptId, itemId: attempt.itemId, website: result.website }
            : {
                type: 'LoginSignInFailed',
                attemptId: attempt.attemptId,
                itemId: attempt.itemId,
                reason: result.reason,
              },
        ];
      }
      case 'CompleteEnvironmentSecretBind': {
        const attempt = requireOpenAttempt(state, 'environment_bind');
        const { result } = command;
        return [
          result.ok
            ? {
                type: 'EnvironmentSecretBound',
                attemptId: attempt.attemptId,
                itemId: attempt.itemId,
                variableName: result.variableName,
                leaseId: result.leaseId,
              }
            : {
                type: 'EnvironmentSecretBindFailed',
                attemptId: attempt.attemptId,
                itemId: attempt.itemId,
                reason: result.reason,
              },
        ];
      }
      case 'CompleteContactFill': {
        const attempt = requireOpenAttempt(state, 'contact_fill');
        const { result } = command;
        return [
          result.ok
            ? { type: 'ContactFilled', attemptId: attempt.attemptId, itemId: attempt.itemId }
            : {
                type: 'ContactFillFailed',
                attemptId: attempt.attemptId,
                itemId: attempt.itemId,
                reason: result.reason,
              },
        ];
      }
      case 'CompletePaymentCardCharge': {
        const attempt = requireOpenAttempt(state, 'card_charge');
        const { result } = command;
        return [
          result.ok
            ? {
                type: 'PaymentCardCharged',
                attemptId: attempt.attemptId,
                itemId: attempt.itemId,
                processorChargeRef: result.processorChargeRef,
                amount: result.amount,
                currency: result.currency,
              }
            : {
                type: 'PaymentCardChargeFailed',
                attemptId: attempt.attemptId,
                itemId: attempt.itemId,
                reason: result.reason,
              },
        ];
      }
    }
  });
}
