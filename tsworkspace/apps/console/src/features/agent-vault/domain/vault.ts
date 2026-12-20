import type { VaultCommand } from './commands';
import type { VaultEvent } from './events';
import { AgentVaultFault, decide, type Decision } from './faults';
import type { ItemKind } from './types';

export interface AdmittedItem {
  readonly itemKind: ItemKind;
  readonly variableName?: string;
}

/** The vault stream is the membership and uniqueness boundary (ADR 0116 section 4). */
export interface VaultState {
  readonly vaultId: string;
  readonly projectId: string;
  readonly ownerPrincipalId: string;
  readonly open: boolean;
  readonly items: ReadonlyMap<string, AdmittedItem>;
}

export const ENVIRONMENT_VARIABLE_PATTERN = /^[A-Za-z_][A-Za-z0-9_]*$/;

export function evolveVault(state: VaultState | undefined, event: VaultEvent): VaultState | undefined {
  switch (event.type) {
    case 'AgentVaultOpened':
      return {
        vaultId: event.vaultId,
        projectId: event.projectId,
        ownerPrincipalId: event.ownerPrincipalId,
        open: true,
        items: new Map(),
      };
    case 'VaultItemAdmitted': {
      if (!state) return state;
      const items = new Map(state.items);
      items.set(event.itemId, {
        itemKind: event.itemKind,
        ...(event.variableName === undefined ? {} : { variableName: event.variableName }),
      });
      return { ...state, items };
    }
    case 'VaultItemReleased': {
      if (!state) return state;
      const items = new Map(state.items);
      items.delete(event.itemId);
      return { ...state, items };
    }
    case 'AgentVaultClosed':
      return state ? { ...state, open: false } : state;
  }
}

export function foldVault(events: readonly VaultEvent[]): VaultState | undefined {
  return events.reduce<VaultState | undefined>(evolveVault, undefined);
}

/** `LiveEnvironmentSecretNames` read model: names are exact, as environment variables are case sensitive. */
export function liveVariableNames(state: VaultState | undefined): ReadonlySet<string> {
  const names = new Set<string>();
  for (const item of state?.items.values() ?? []) {
    if (item.variableName !== undefined) names.add(item.variableName);
  }
  return names;
}

function requireOpen(state: VaultState | undefined): VaultState {
  if (!state) throw new AgentVaultFault('NOT_FOUND', 'The vault does not exist.');
  if (!state.open) throw new AgentVaultFault('VAULT_NOT_OPEN');
  return state;
}

export function decideVault(state: VaultState | undefined, command: VaultCommand): Decision<VaultEvent> {
  return decide<VaultEvent>(() => {
    switch (command.type) {
      case 'OpenAgentVault': {
        if (state?.open) throw new AgentVaultFault('VAULT_ALREADY_OPEN');
        if (command.caller.principalId.trim() === '')
          throw new AgentVaultFault('COMMAND_INVALID', 'An owner is required.');
        return [
          {
            type: 'AgentVaultOpened',
            vaultId: command.vaultId,
            projectId: command.projectId,
            ownerPrincipalId: command.caller.principalId,
          },
        ];
      }
      case 'AdmitVaultItem': {
        const vault = requireOpen(state);
        if (command.caller.principalId !== vault.ownerPrincipalId) throw new AgentVaultFault('NOT_VAULT_OWNER');
        if (vault.items.has(command.itemId)) throw new AgentVaultFault('ITEM_ALREADY_ADMITTED');
        let variableName: string | undefined;
        if (command.itemKind === 'environment_secret') {
          variableName = command.variableName?.trim();
          if (!variableName) throw new AgentVaultFault('VARIABLE_NAME_REQUIRED');
          if (!ENVIRONMENT_VARIABLE_PATTERN.test(variableName)) {
            throw new AgentVaultFault('COMMAND_INVALID', 'A variable name uses letters, digits and underscores only.');
          }
          if (liveVariableNames(vault).has(variableName)) throw new AgentVaultFault('VARIABLE_NAME_TAKEN');
        }
        return [
          {
            type: 'VaultItemAdmitted',
            vaultId: vault.vaultId,
            itemId: command.itemId,
            itemKind: command.itemKind,
            ...(variableName === undefined ? {} : { variableName }),
          },
        ];
      }
      case 'ReleaseVaultItem': {
        if (!state) throw new AgentVaultFault('NOT_FOUND', 'The vault does not exist.');
        if (!state.items.has(command.itemId)) throw new AgentVaultFault('ITEM_NOT_ADMITTED');
        return [{ type: 'VaultItemReleased', vaultId: state.vaultId, itemId: command.itemId }];
      }
      case 'CloseAgentVault': {
        const vault = requireOpen(state);
        const isOwner = command.caller.principalId === vault.ownerPrincipalId;
        if (!isOwner && !command.caller.projectAdmin) throw new AgentVaultFault('NOT_PERMITTED');
        if (vault.items.size > 0) throw new AgentVaultFault('VAULT_HAS_LIVE_ITEMS');
        return [{ type: 'AgentVaultClosed', vaultId: vault.vaultId }];
      }
    }
  });
}
