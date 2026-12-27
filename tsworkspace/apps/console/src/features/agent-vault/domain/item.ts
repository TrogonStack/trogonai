import type { ItemCommand, ReserveEvidence } from './commands';
import type { ItemEvent } from './events';
import { AgentVaultFault, decide, type Decision } from './faults';
import { MAX_HINT_LENGTH, type CardStage, type ItemKind, type ItemLifecycle, type WriteAbortReason } from './types';

export interface CardFacts {
  readonly stage: CardStage;
  readonly processorTokenRef?: string;
  readonly lastFour?: string;
  readonly expiryMonth?: number;
  readonly expiryYear?: number;
  readonly rejection?: string;
}

export interface ItemState {
  readonly itemId: string;
  readonly vaultId: string;
  readonly kind: ItemKind;
  readonly lifecycle: ItemLifecycle;
  readonly profileId?: string;
  readonly websites: readonly string[];
  readonly variableName?: string;
  readonly label?: string;
  readonly usageHint: string;
  readonly secretRef?: string;
  readonly secretVersion?: number;
  readonly card?: CardFacts;
  readonly abortReason?: WriteAbortReason;
}

function reserved(event: { itemId: string; vaultId: string }, kind: ItemKind, extra: Partial<ItemState>): ItemState {
  return {
    itemId: event.itemId,
    vaultId: event.vaultId,
    kind,
    lifecycle: 'reserved',
    websites: [],
    usageHint: '',
    ...extra,
  };
}

export function evolveItem(state: ItemState | undefined, event: ItemEvent): ItemState | undefined {
  switch (event.type) {
    case 'LoginReserved':
      return reserved(event, 'login', { profileId: event.profileId, websites: event.websites });
    case 'PaymentCardReserved':
      return reserved(event, 'payment_card', { profileId: event.profileId, card: { stage: 'reserved' } });
    case 'ContactReserved':
      return reserved(event, 'contact', { profileId: event.profileId });
    case 'EnvironmentSecretReserved':
      return reserved(event, 'environment_secret', { variableName: event.variableName, label: event.label });
  }
  if (!state) return state;
  switch (event.type) {
    case 'VaultItemSecretStored':
      return { ...state, lifecycle: 'secret_stored', secretRef: event.secretRef, secretVersion: event.secretVersion };
    case 'VaultItemSecretReplaced':
      return { ...state, secretRef: event.secretRef, secretVersion: event.secretVersion };
    case 'PaymentCardTokenized':
      return {
        ...state,
        card: {
          stage: 'tokenized',
          processorTokenRef: event.processorTokenRef,
          lastFour: event.lastFour,
          expiryMonth: event.expiryMonth,
          expiryYear: event.expiryYear,
        },
      };
    case 'PaymentCardVerified':
      return state.card ? { ...state, card: { ...state.card, stage: 'verified' } } : state;
    case 'PaymentCardRejected':
      return state.card ? { ...state, card: { ...state.card, stage: 'rejected', rejection: event.reason } } : state;
    case 'VaultItemActivated':
      return { ...state, lifecycle: 'active' };
    case 'VaultItemHintRevised':
      return { ...state, usageHint: event.usageHint };
    case 'VaultItemDisabled':
      return { ...state, lifecycle: 'disabled' };
    case 'VaultItemEnabled':
      return { ...state, lifecycle: 'active' };
    case 'VaultItemWriteAborted':
      return { ...state, lifecycle: 'write_aborted', abortReason: event.reason };
    case 'VaultItemDestructionScheduled':
      return { ...state, lifecycle: 'destruction_scheduled' };
    case 'VaultItemDestroyed':
      return { ...state, lifecycle: 'destroyed' };
    default:
      return state;
  }
}

export function foldItem(events: readonly ItemEvent[]): ItemState | undefined {
  return events.reduce<ItemState | undefined>(evolveItem, undefined);
}

export function normalizeHint(value: string): string {
  const hint = value.trim();
  if (hint.length > MAX_HINT_LENGTH) {
    throw new AgentVaultFault('COMMAND_INVALID', `A hint is at most ${MAX_HINT_LENGTH} characters.`);
  }
  return hint;
}

/** Websites are matching metadata: scheme and trailing slash are dropped, host is lower-cased. */
export function normalizeWebsite(value: string): string {
  const site = value
    .trim()
    .replace(/^https?:\/\//i, '')
    .replace(/\/+$/, '')
    .toLowerCase();
  if (/\s/.test(site)) throw new AgentVaultFault('COMMAND_INVALID', `"${value.trim()}" is not a website.`);
  return site;
}

export function normalizeWebsites(values: readonly string[]): readonly string[] {
  const sites = values.map(normalizeWebsite).filter((site) => site !== '');
  return [...new Set(sites)];
}

function requireState(state: ItemState | undefined): ItemState {
  if (!state) throw new AgentVaultFault('NOT_FOUND', 'The item does not exist.');
  return state;
}

function requireOwner(callerIsOwner: boolean): void {
  if (!callerIsOwner) throw new AgentVaultFault('NOT_VAULT_OWNER');
}

function requireReservable(state: ItemState | undefined, evidence: ReserveEvidence): void {
  if (state) throw new AgentVaultFault('ITEM_ALREADY_RESERVED');
  requireOwner(evidence.callerIsOwner);
  if (!evidence.admitted) throw new AgentVaultFault('ITEM_NOT_ADMITTED');
}

function withHint(events: readonly ItemEvent[], itemId: string, usageHint: string): readonly ItemEvent[] {
  const hint = normalizeHint(usageHint);
  return hint === '' ? events : [...events, { type: 'VaultItemHintRevised', itemId, usageHint: hint }];
}

function validateCardFacts(facts: { lastFour: string; expiryMonth: number; expiryYear: number }): void {
  if (!/^\d{4}$/.test(facts.lastFour))
    throw new AgentVaultFault('COMMAND_INVALID', 'The last four digits are invalid.');
  if (!Number.isInteger(facts.expiryMonth) || facts.expiryMonth < 1 || facts.expiryMonth > 12) {
    throw new AgentVaultFault('COMMAND_INVALID', 'The expiry month is invalid.');
  }
  if (!Number.isInteger(facts.expiryYear) || facts.expiryYear < 2000) {
    throw new AgentVaultFault('COMMAND_INVALID', 'The expiry year is invalid.');
  }
}

export function decideItem(state: ItemState | undefined, command: ItemCommand): Decision<ItemEvent> {
  return decide(() => {
    switch (command.type) {
      case 'AddLogin': {
        requireReservable(state, command.evidence);
        const websites = normalizeWebsites(command.websites);
        if (websites.length === 0) throw new AgentVaultFault('LOGIN_NEEDS_WEBSITE');
        return withHint(
          [
            {
              type: 'LoginReserved',
              itemId: command.itemId,
              vaultId: command.vaultId,
              profileId: command.profileId,
              websites,
            },
          ],
          command.itemId,
          command.usageHint,
        );
      }
      case 'AddPaymentCard': {
        requireReservable(state, command.evidence);
        return withHint(
          [
            {
              type: 'PaymentCardReserved',
              itemId: command.itemId,
              vaultId: command.vaultId,
              profileId: command.profileId,
            },
          ],
          command.itemId,
          command.usageHint,
        );
      }
      case 'AddContact': {
        requireReservable(state, command.evidence);
        const hint = normalizeHint(command.usageHint);
        return [
          { type: 'ContactReserved', itemId: command.itemId, vaultId: command.vaultId, profileId: command.profileId },
          ...(hint === '' ? [] : [{ type: 'VaultItemHintRevised', itemId: command.itemId, usageHint: hint } as const]),
          { type: 'VaultItemActivated', itemId: command.itemId },
        ];
      }
      case 'AddEnvironmentSecret': {
        requireReservable(state, command.evidence);
        const variableName = command.variableName.trim();
        if (variableName === '') throw new AgentVaultFault('VARIABLE_NAME_REQUIRED');
        return withHint(
          [
            {
              type: 'EnvironmentSecretReserved',
              itemId: command.itemId,
              vaultId: command.vaultId,
              variableName,
              label: command.label.trim(),
            },
          ],
          command.itemId,
          command.usageHint,
        );
      }
      case 'StoreVaultItemSecret': {
        const item = requireState(state);
        if (item.kind === 'contact') throw new AgentVaultFault('NO_SECRET_MATERIAL');
        if (item.lifecycle !== 'reserved') throw new AgentVaultFault('INVALID_LIFECYCLE');
        if (!command.outcome.stored)
          return [{ type: 'VaultItemWriteAborted', itemId: item.itemId, reason: command.outcome.reason }];
        if (item.kind === 'payment_card' && item.card?.stage !== 'verified')
          throw new AgentVaultFault('CARD_NOT_VERIFIED');
        return [
          {
            type: 'VaultItemSecretStored',
            itemId: item.itemId,
            secretRef: command.outcome.secretRef,
            secretVersion: command.outcome.secretVersion,
          },
        ];
      }
      case 'TokenizePaymentCard': {
        const item = requireState(state);
        if (item.kind !== 'payment_card') throw new AgentVaultFault('INVALID_LIFECYCLE', 'Only a card is tokenized.');
        if (item.lifecycle !== 'reserved' || item.card?.stage !== 'reserved')
          throw new AgentVaultFault('INVALID_LIFECYCLE');
        validateCardFacts(command);
        return [
          {
            type: 'PaymentCardTokenized',
            itemId: item.itemId,
            processorTokenRef: command.processorTokenRef,
            lastFour: command.lastFour,
            expiryMonth: command.expiryMonth,
            expiryYear: command.expiryYear,
          },
        ];
      }
      case 'RecordPaymentCardVerification': {
        const item = requireState(state);
        if (item.kind !== 'payment_card') throw new AgentVaultFault('INVALID_LIFECYCLE', 'Only a card is verified.');
        if (item.lifecycle !== 'reserved' || item.card?.stage !== 'tokenized' || !item.card.processorTokenRef) {
          throw new AgentVaultFault('INVALID_LIFECYCLE');
        }
        if (command.outcome.valid) {
          return [{ type: 'PaymentCardVerified', itemId: item.itemId, processorTokenRef: item.card.processorTokenRef }];
        }
        return [
          { type: 'PaymentCardRejected', itemId: item.itemId, reason: command.outcome.reason },
          { type: 'VaultItemWriteAborted', itemId: item.itemId, reason: 'card_rejected' },
        ];
      }
      case 'ActivateVaultItem': {
        const item = requireState(state);
        if (item.kind === 'contact') {
          if (item.lifecycle !== 'reserved') throw new AgentVaultFault('INVALID_LIFECYCLE');
          return [{ type: 'VaultItemActivated', itemId: item.itemId }];
        }
        if (item.kind === 'payment_card' && item.card?.stage !== 'verified')
          throw new AgentVaultFault('CARD_NOT_VERIFIED');
        if (item.lifecycle !== 'secret_stored') throw new AgentVaultFault('INVALID_LIFECYCLE');
        return [{ type: 'VaultItemActivated', itemId: item.itemId }];
      }
      case 'ReplaceVaultItemSecret': {
        const item = requireState(state);
        requireOwner(command.callerIsOwner);
        if (item.kind === 'contact') throw new AgentVaultFault('NO_SECRET_MATERIAL');
        if (item.lifecycle !== 'active') throw new AgentVaultFault('ITEM_NOT_ACTIVE');
        if (command.secretVersion <= (item.secretVersion ?? 0)) {
          throw new AgentVaultFault('COMMAND_INVALID', 'A replacement needs a newer secret version.');
        }
        const replaced = {
          type: 'VaultItemSecretReplaced',
          itemId: item.itemId,
          secretRef: command.secretRef,
          secretVersion: command.secretVersion,
        } as const;
        if (item.kind === 'payment_card') {
          if (!command.card)
            throw new AgentVaultFault('CARD_NOT_VERIFIED', 'A replacement card must be captured and verified.');
          validateCardFacts(command.card);
          return [
            { type: 'PaymentCardTokenized', itemId: item.itemId, ...command.card },
            { type: 'PaymentCardVerified', itemId: item.itemId, processorTokenRef: command.card.processorTokenRef },
            replaced,
          ];
        }
        if (command.card) throw new AgentVaultFault('COMMAND_INVALID', 'Only a card is re-captured.');
        return [replaced];
      }
      case 'ReviseVaultItemHint': {
        const item = requireState(state);
        requireOwner(command.callerIsOwner);
        if (item.lifecycle !== 'active' && item.lifecycle !== 'disabled') throw new AgentVaultFault('ITEM_NOT_ACTIVE');
        return [{ type: 'VaultItemHintRevised', itemId: item.itemId, usageHint: normalizeHint(command.usageHint) }];
      }
      case 'DisableVaultItem': {
        const item = requireState(state);
        requireOwner(command.callerIsOwner);
        if (item.lifecycle !== 'active') throw new AgentVaultFault('ITEM_NOT_ACTIVE');
        return [{ type: 'VaultItemDisabled', itemId: item.itemId }];
      }
      case 'EnableVaultItem': {
        const item = requireState(state);
        requireOwner(command.callerIsOwner);
        if (item.lifecycle !== 'disabled')
          throw new AgentVaultFault('INVALID_LIFECYCLE', 'Only a disabled item is enabled.');
        return [{ type: 'VaultItemEnabled', itemId: item.itemId }];
      }
      case 'DestroyVaultItem': {
        const item = requireState(state);
        requireOwner(command.callerIsOwner);
        if (item.lifecycle !== 'disabled' && item.lifecycle !== 'write_aborted')
          throw new AgentVaultFault('ITEM_NOT_DISABLED');
        return [{ type: 'VaultItemDestructionScheduled', itemId: item.itemId }];
      }
      case 'CompleteVaultItemDestruction': {
        const item = requireState(state);
        if (item.lifecycle !== 'destruction_scheduled') throw new AgentVaultFault('INVALID_LIFECYCLE');
        return [{ type: 'VaultItemDestroyed', itemId: item.itemId }];
      }
    }
  });
}

/** An item that counts toward the vault: admitted and not yet destroyed. */
export function isLiveItem(state: ItemState): boolean {
  return state.lifecycle !== 'destroyed';
}
