import type { GrantCommand } from './commands';
import type { GrantEvent } from './events';
import { AgentVaultFault, decide, type Decision } from './faults';
import { useKindOf, type UseKind } from './types';

export interface GrantState {
  readonly grantId: string;
  readonly vaultId: string;
  readonly itemId: string;
  readonly agentId: string;
  readonly useKind: UseKind;
  readonly live: boolean;
}

export function evolveGrant(state: GrantState | undefined, event: GrantEvent): GrantState | undefined {
  switch (event.type) {
    case 'VaultUseGranted':
      return {
        grantId: event.grantId,
        vaultId: event.vaultId,
        itemId: event.itemId,
        agentId: event.agentId,
        useKind: event.useKind,
        live: true,
      };
    case 'VaultUseGrantRevoked':
      return state ? { ...state, live: false } : state;
  }
}

export function foldGrant(events: readonly GrantEvent[]): GrantState | undefined {
  return events.reduce<GrantState | undefined>(evolveGrant, undefined);
}

export function decideGrant(state: GrantState | undefined, command: GrantCommand): Decision<GrantEvent> {
  return decide<GrantEvent>(() => {
    switch (command.type) {
      case 'GrantVaultUse': {
        const { evidence } = command;
        if (!evidence.callerIsOwner) throw new AgentVaultFault('NOT_VAULT_OWNER');
        if (!evidence.vaultOpen) throw new AgentVaultFault('VAULT_NOT_OPEN');
        if (!evidence.itemActive) throw new AgentVaultFault('ITEM_NOT_ACTIVE');
        if (command.agentId.trim() === '') throw new AgentVaultFault('COMMAND_INVALID', 'An agent is required.');
        if (useKindOf[evidence.itemKind] !== command.useKind) throw new AgentVaultFault('USE_KIND_MISMATCH');
        if (state?.live) throw new AgentVaultFault('GRANT_ALREADY_LIVE');
        return [
          {
            type: 'VaultUseGranted',
            grantId: command.grantId,
            vaultId: command.vaultId,
            itemId: command.itemId,
            agentId: command.agentId,
            useKind: command.useKind,
          },
        ];
      }
      case 'RevokeVaultUseGrant': {
        if (!state) throw new AgentVaultFault('NOT_FOUND', 'The grant does not exist.');
        if (!command.callerIsOwner && !command.callerIsAdministrator) throw new AgentVaultFault('NOT_PERMITTED');
        if (!state.live) throw new AgentVaultFault('GRANT_NOT_ACTIVE');
        return [{ type: 'VaultUseGrantRevoked', grantId: state.grantId }];
      }
    }
  });
}
