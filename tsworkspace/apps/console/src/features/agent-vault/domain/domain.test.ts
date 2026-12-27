import { describe, expect, it } from 'vitest';

import { decideAttempt, foldAttempt } from './attempt';
import type { ItemCommand, UseEvidence } from './commands';
import type { AttemptEvent, GrantEvent, ItemEvent, VaultEvent } from './events';
import type { AgentVaultFaultReason, Decision } from './faults';
import { decideGrant, foldGrant } from './grant';
import { decideItem, foldItem, type ItemState } from './item';
import type { Caller } from './types';
import { decideVault, foldVault } from './vault';
import { toListEntry } from './view';

const owner: Caller = { principalId: 'person_1', projectAdmin: false };
const admin: Caller = { principalId: 'admin_1', projectAdmin: true };
const evidence = { admitted: true, callerIsOwner: true };

function events<E>(decision: Decision<E>): readonly E[] {
  if (!decision.ok) throw new Error(`rejected with ${decision.fault.reason}`);
  return decision.events;
}

function rejection<E>(decision: Decision<E>): AgentVaultFaultReason {
  if (decision.ok) throw new Error('expected a rejection');
  return decision.fault.reason;
}

function types(list: readonly { type: string }[]): string[] {
  return list.map((event) => event.type);
}

// Vault stream

function openVault(): VaultEvent[] {
  return [...events(decideVault(undefined, { type: 'OpenAgentVault', vaultId: 'v1', projectId: 'p1', caller: owner }))];
}

function admit(
  history: VaultEvent[],
  itemId: string,
  itemKind: 'login' | 'environment_secret' | 'contact' | 'payment_card',
  variableName?: string,
): Decision<VaultEvent> {
  return decideVault(foldVault(history), {
    type: 'AdmitVaultItem',
    vaultId: 'v1',
    itemId,
    itemKind,
    ...(variableName === undefined ? {} : { variableName }),
    caller: owner,
  });
}

describe('AgentVault stream', () => {
  it('lets the owner open a vault', () => {
    const history = openVault();
    expect(types(history)).toEqual(['AgentVaultOpened']);
    expect(foldVault(history)).toMatchObject({ open: true, ownerPrincipalId: 'person_1' });
  });

  it('rejects a second open vault for the same owner and project', () => {
    const history = openVault();
    expect(
      rejection(
        decideVault(foldVault(history), { type: 'OpenAgentVault', vaultId: 'v1', projectId: 'p1', caller: owner }),
      ),
    ).toBe('VAULT_ALREADY_OPEN');
  });

  it('admits an item and rejects admitting it twice', () => {
    const history = openVault();
    history.push(...events(admit(history, 'i1', 'login')));
    expect(foldVault(history)?.items.has('i1')).toBe(true);
    expect(rejection(admit(history, 'i1', 'login'))).toBe('ITEM_ALREADY_ADMITTED');
  });

  it('rejects admission on a closed vault', () => {
    const history = openVault();
    history.push(...events(decideVault(foldVault(history), { type: 'CloseAgentVault', vaultId: 'v1', caller: owner })));
    expect(rejection(admit(history, 'i1', 'login'))).toBe('VAULT_NOT_OPEN');
  });

  it('rejects a duplicate live variable name and frees it on release', () => {
    const history = openVault();
    history.push(...events(admit(history, 'i1', 'environment_secret', 'OPENAI_API_KEY')));
    expect(rejection(admit(history, 'i2', 'environment_secret', 'OPENAI_API_KEY'))).toBe('VARIABLE_NAME_TAKEN');
    history.push(...events(decideVault(foldVault(history), { type: 'ReleaseVaultItem', vaultId: 'v1', itemId: 'i1' })));
    expect(events(admit(history, 'i2', 'environment_secret', 'OPENAI_API_KEY'))).toHaveLength(1);
  });

  it('rejects an env secret without a valid variable name', () => {
    const history = openVault();
    expect(rejection(admit(history, 'i1', 'environment_secret', ''))).toBe('VARIABLE_NAME_REQUIRED');
    expect(rejection(admit(history, 'i1', 'environment_secret', '1BAD'))).toBe('COMMAND_INVALID');
  });

  it('closes an empty vault', () => {
    const history = openVault();
    const closed = events(decideVault(foldVault(history), { type: 'CloseAgentVault', vaultId: 'v1', caller: owner }));
    expect(types(closed)).toEqual(['AgentVaultClosed']);
  });

  it('rejects close while items remain', () => {
    const history = openVault();
    history.push(...events(admit(history, 'i1', 'login')));
    expect(rejection(decideVault(foldVault(history), { type: 'CloseAgentVault', vaultId: 'v1', caller: owner }))).toBe(
      'VAULT_HAS_LIVE_ITEMS',
    );
  });

  it('rejects close by a caller who is neither owner nor administrator', () => {
    const history = openVault();
    const stranger: Caller = { principalId: 'someone', projectAdmin: false };
    expect(
      rejection(decideVault(foldVault(history), { type: 'CloseAgentVault', vaultId: 'v1', caller: stranger })),
    ).toBe('NOT_PERMITTED');
    expect(
      events(decideVault(foldVault(history), { type: 'CloseAgentVault', vaultId: 'v1', caller: admin })),
    ).toHaveLength(1);
  });
});

// VaultItem stream

function applyItem(history: ItemEvent[], command: ItemCommand): ItemEvent[] {
  history.push(...events(decideItem(foldItem(history), command)));
  return history;
}

function activeEnvSecret(): ItemEvent[] {
  const history: ItemEvent[] = [];
  applyItem(history, {
    type: 'AddEnvironmentSecret',
    itemId: 'i1',
    vaultId: 'v1',
    variableName: 'OPENAI_API_KEY',
    label: 'OpenAI key',
    usageHint: '',
    evidence,
  });
  applyItem(history, {
    type: 'StoreVaultItemSecret',
    itemId: 'i1',
    outcome: { stored: true, secretRef: 's1', secretVersion: 1 },
  });
  applyItem(history, { type: 'ActivateVaultItem', itemId: 'i1' });
  return history;
}

function stateOf(history: ItemEvent[]): ItemState {
  const state = foldItem(history);
  if (!state) throw new Error('no state');
  return state;
}

describe('VaultItem stream', () => {
  it('reserves a login with a hint and normalized websites', () => {
    const decided = events(
      decideItem(undefined, {
        type: 'AddLogin',
        itemId: 'i1',
        vaultId: 'v1',
        profileId: 'prof1',
        websites: ['https://GitHub.com/', 'github.com', 'gist.github.com'],
        usageHint: 'for repos',
        evidence,
      }),
    );
    expect(types(decided)).toEqual(['LoginReserved', 'VaultItemHintRevised']);
    expect(foldItem([...decided])?.websites).toEqual(['github.com', 'gist.github.com']);
  });

  it('rejects a login with no website', () => {
    expect(
      rejection(
        decideItem(undefined, {
          type: 'AddLogin',
          itemId: 'i1',
          vaultId: 'v1',
          profileId: 'prof1',
          websites: ['  '],
          usageHint: '',
          evidence,
        }),
      ),
    ).toBe('LOGIN_NEEDS_WEBSITE');
  });

  it('rejects an add that the vault did not admit', () => {
    expect(
      rejection(
        decideItem(undefined, {
          type: 'AddContact',
          itemId: 'i1',
          vaultId: 'v1',
          profileId: 'prof1',
          usageHint: '',
          evidence: { admitted: false, callerIsOwner: true },
        }),
      ),
    ).toBe('ITEM_NOT_ADMITTED');
  });

  it('activates a contact immediately', () => {
    const decided = events(
      decideItem(undefined, {
        type: 'AddContact',
        itemId: 'i1',
        vaultId: 'v1',
        profileId: 'prof1',
        usageHint: '',
        evidence,
      }),
    );
    expect(types(decided)).toEqual(['ContactReserved', 'VaultItemActivated']);
    expect(foldItem([...decided])?.lifecycle).toBe('active');
  });

  it('stores and activates an env secret', () => {
    expect(stateOf(activeEnvSecret())).toMatchObject({ lifecycle: 'active', secretRef: 's1', secretVersion: 1 });
  });

  it('aborts the write when the secret store fails', () => {
    const history: ItemEvent[] = [];
    applyItem(history, {
      type: 'AddEnvironmentSecret',
      itemId: 'i1',
      vaultId: 'v1',
      variableName: 'A',
      label: '',
      usageHint: '',
      evidence,
    });
    applyItem(history, {
      type: 'StoreVaultItemSecret',
      itemId: 'i1',
      outcome: { stored: false, reason: 'secret_store_unavailable' },
    });
    expect(stateOf(history)).toMatchObject({ lifecycle: 'write_aborted', abortReason: 'secret_store_unavailable' });
  });

  describe('payment card', () => {
    function reservedCard(): ItemEvent[] {
      const history: ItemEvent[] = [];
      applyItem(history, {
        type: 'AddPaymentCard',
        itemId: 'c1',
        vaultId: 'v1',
        profileId: 'prof1',
        usageHint: '',
        evidence,
      });
      applyItem(history, {
        type: 'TokenizePaymentCard',
        itemId: 'c1',
        processorTokenRef: 'tok1',
        lastFour: '4242',
        expiryMonth: 4,
        expiryYear: 2030,
      });
      return history;
    }

    it('is usable only after tokenize and verify', () => {
      const history = reservedCard();
      expect(rejection(decideItem(foldItem(history), { type: 'ActivateVaultItem', itemId: 'c1' }))).toBe(
        'CARD_NOT_VERIFIED',
      );
      applyItem(history, { type: 'RecordPaymentCardVerification', itemId: 'c1', outcome: { valid: true } });
      applyItem(history, {
        type: 'StoreVaultItemSecret',
        itemId: 'c1',
        outcome: { stored: true, secretRef: 's1', secretVersion: 1 },
      });
      applyItem(history, { type: 'ActivateVaultItem', itemId: 'c1' });
      expect(stateOf(history)).toMatchObject({ lifecycle: 'active', card: { lastFour: '4242', stage: 'verified' } });
    });

    it('rejects storing an unverified card token', () => {
      const history = reservedCard();
      expect(
        rejection(
          decideItem(foldItem(history), {
            type: 'StoreVaultItemSecret',
            itemId: 'c1',
            outcome: { stored: true, secretRef: 's1', secretVersion: 1 },
          }),
        ),
      ).toBe('CARD_NOT_VERIFIED');
    });

    it('aborts the write when the processor rejects the card', () => {
      const history = reservedCard();
      const decided = events(
        decideItem(foldItem(history), {
          type: 'RecordPaymentCardVerification',
          itemId: 'c1',
          outcome: { valid: false, reason: 'declined_by_issuer' },
        }),
      );
      expect(types(decided)).toEqual(['PaymentCardRejected', 'VaultItemWriteAborted']);
      history.push(...decided);
      expect(stateOf(history)).toMatchObject({ lifecycle: 'write_aborted', abortReason: 'card_rejected' });
    });

    it('lists only the last four and the expiry', () => {
      const history = reservedCard();
      const entry = toListEntry(
        stateOf(history),
        { kind: 'payment_card', cardholderName: 'M', nickname: '', billingAddress: '' },
        new Date(0),
      );
      expect(entry.lastFour).toBe('4242');
      expect(entry.secondary).toBe('Ending 4242, expires 04/30');
    });
  });

  it('replaces a secret with a newer version only', () => {
    const history = activeEnvSecret();
    expect(
      rejection(
        decideItem(foldItem(history), {
          type: 'ReplaceVaultItemSecret',
          itemId: 'i1',
          secretRef: 's1',
          secretVersion: 1,
          callerIsOwner: true,
        }),
      ),
    ).toBe('COMMAND_INVALID');
    applyItem(history, {
      type: 'ReplaceVaultItemSecret',
      itemId: 'i1',
      secretRef: 's1',
      secretVersion: 2,
      callerIsOwner: true,
    });
    expect(stateOf(history).secretVersion).toBe(2);
  });

  it('rejects replacing a secret for a caller who is not the owner', () => {
    expect(
      rejection(
        decideItem(foldItem(activeEnvSecret()), {
          type: 'ReplaceVaultItemSecret',
          itemId: 'i1',
          secretRef: 's1',
          secretVersion: 2,
          callerIsOwner: false,
        }),
      ),
    ).toBe('NOT_VAULT_OWNER');
  });

  it('revises the hint', () => {
    const history = activeEnvSecret();
    applyItem(history, {
      type: 'ReviseVaultItemHint',
      itemId: 'i1',
      usageHint: 'Only for research',
      callerIsOwner: true,
    });
    expect(stateOf(history).usageHint).toBe('Only for research');
    expect(
      rejection(
        decideItem(foldItem(history), {
          type: 'ReviseVaultItemHint',
          itemId: 'i1',
          usageHint: 'x'.repeat(281),
          callerIsOwner: true,
        }),
      ),
    ).toBe('COMMAND_INVALID');
  });

  it('disables and re-enables an item', () => {
    const history = activeEnvSecret();
    applyItem(history, { type: 'DisableVaultItem', itemId: 'i1', callerIsOwner: true });
    expect(stateOf(history).lifecycle).toBe('disabled');
    expect(
      rejection(decideItem(foldItem(history), { type: 'DisableVaultItem', itemId: 'i1', callerIsOwner: true })),
    ).toBe('ITEM_NOT_ACTIVE');
    applyItem(history, { type: 'EnableVaultItem', itemId: 'i1', callerIsOwner: true });
    expect(stateOf(history).lifecycle).toBe('active');
    expect(
      rejection(decideItem(foldItem(history), { type: 'EnableVaultItem', itemId: 'i1', callerIsOwner: true })),
    ).toBe('INVALID_LIFECYCLE');
  });

  it('destroys a disabled item and rejects destroying an active one', () => {
    const history = activeEnvSecret();
    expect(
      rejection(decideItem(foldItem(history), { type: 'DestroyVaultItem', itemId: 'i1', callerIsOwner: true })),
    ).toBe('ITEM_NOT_DISABLED');
    applyItem(history, { type: 'DisableVaultItem', itemId: 'i1', callerIsOwner: true });
    applyItem(history, { type: 'DestroyVaultItem', itemId: 'i1', callerIsOwner: true });
    expect(stateOf(history).lifecycle).toBe('destruction_scheduled');
    applyItem(history, { type: 'CompleteVaultItemDestruction', itemId: 'i1' });
    expect(stateOf(history).lifecycle).toBe('destroyed');
  });

  it('destroys an item whose write was aborted', () => {
    const history: ItemEvent[] = [];
    applyItem(history, {
      type: 'AddEnvironmentSecret',
      itemId: 'i1',
      vaultId: 'v1',
      variableName: 'A',
      label: '',
      usageHint: '',
      evidence,
    });
    applyItem(history, {
      type: 'StoreVaultItemSecret',
      itemId: 'i1',
      outcome: { stored: false, reason: 'secret_store_unavailable' },
    });
    applyItem(history, { type: 'DestroyVaultItem', itemId: 'i1', callerIsOwner: true });
    expect(stateOf(history).lifecycle).toBe('destruction_scheduled');
  });
});

// Grant and attempt streams

function grantHistory(): GrantEvent[] {
  return [
    ...events(
      decideGrant(undefined, {
        type: 'GrantVaultUse',
        grantId: 'g1',
        vaultId: 'v1',
        itemId: 'i1',
        agentId: 'agent_research',
        useKind: 'environment_bind',
        evidence: { callerIsOwner: true, vaultOpen: true, itemKind: 'environment_secret', itemActive: true },
      }),
    ),
  ];
}

describe('VaultUseGrant stream', () => {
  it('grants an agent a use that matches the item kind', () => {
    expect(foldGrant(grantHistory())).toMatchObject({ live: true, agentId: 'agent_research' });
  });

  it('rejects a use kind that does not match the item kind', () => {
    expect(
      rejection(
        decideGrant(undefined, {
          type: 'GrantVaultUse',
          grantId: 'g1',
          vaultId: 'v1',
          itemId: 'i1',
          agentId: 'a',
          useKind: 'card_charge',
          evidence: { callerIsOwner: true, vaultOpen: true, itemKind: 'login', itemActive: true },
        }),
      ),
    ).toBe('USE_KIND_MISMATCH');
  });

  it('rejects a grant on an inactive item or a closed vault', () => {
    const base = {
      type: 'GrantVaultUse' as const,
      grantId: 'g1',
      vaultId: 'v1',
      itemId: 'i1',
      agentId: 'a',
      useKind: 'login_sign_in' as const,
    };
    expect(
      rejection(
        decideGrant(undefined, {
          ...base,
          evidence: { callerIsOwner: true, vaultOpen: true, itemKind: 'login', itemActive: false },
        }),
      ),
    ).toBe('ITEM_NOT_ACTIVE');
    expect(
      rejection(
        decideGrant(undefined, {
          ...base,
          evidence: { callerIsOwner: true, vaultOpen: false, itemKind: 'login', itemActive: true },
        }),
      ),
    ).toBe('VAULT_NOT_OPEN');
  });

  it('lets an administrator revoke a grant, then re-grant it', () => {
    const history = grantHistory();
    history.push(
      ...events(
        decideGrant(foldGrant(history), {
          type: 'RevokeVaultUseGrant',
          grantId: 'g1',
          callerIsOwner: false,
          callerIsAdministrator: true,
        }),
      ),
    );
    expect(foldGrant(history)?.live).toBe(false);
    expect(
      rejection(
        decideGrant(foldGrant(history), {
          type: 'RevokeVaultUseGrant',
          grantId: 'g1',
          callerIsOwner: true,
          callerIsAdministrator: false,
        }),
      ),
    ).toBe('GRANT_NOT_ACTIVE');
  });
});

const liveEvidence: UseEvidence = {
  grant: { grantId: 'g1', live: true, agentId: 'agent_research', itemId: 'i1', useKind: 'login_sign_in' },
  itemActive: true,
  itemKind: 'login',
  vaultOpen: true,
};

function request(evidence: UseEvidence, state?: ReturnType<typeof foldAttempt>) {
  return decideAttempt(state, {
    type: 'RequestVaultItemUse',
    attemptId: 'a1',
    sessionId: 's1',
    agentId: 'agent_research',
    itemId: 'i1',
    useKind: 'login_sign_in',
    evidence,
  });
}

describe('VaultUseAttempt stream', () => {
  it('starts an attempt for a granted login', () => {
    expect(types(events(request(liveEvidence)))).toEqual(['VaultUseAttemptStarted']);
  });

  it('rejects use without a grant, with a revoked grant, or for another agent', () => {
    expect(rejection(request({ ...liveEvidence, grant: undefined }))).toBe('GRANT_NOT_ACTIVE');
    expect(rejection(request({ ...liveEvidence, grant: { ...liveEvidence.grant!, live: false } }))).toBe(
      'GRANT_NOT_ACTIVE',
    );
    expect(rejection(request({ ...liveEvidence, grant: { ...liveEvidence.grant!, agentId: 'other' } }))).toBe(
      'GRANT_NOT_ACTIVE',
    );
  });

  it('rejects use of a disabled item or a closed vault', () => {
    expect(rejection(request({ ...liveEvidence, itemActive: false }))).toBe('ITEM_NOT_ACTIVE');
    expect(rejection(request({ ...liveEvidence, vaultOpen: false }))).toBe('VAULT_NOT_OPEN');
  });

  function started(): AttemptEvent[] {
    return [...events(request(liveEvidence))];
  }

  it('completes a sign in', () => {
    const history = started();
    history.push(
      ...events(
        decideAttempt(foldAttempt(history), {
          type: 'CompleteLoginSignIn',
          attemptId: 'a1',
          result: { ok: true, website: 'github.com' },
        }),
      ),
    );
    expect(types(history)).toEqual(['VaultUseAttemptStarted', 'LoginSignedIn']);
    expect(foldAttempt(history)?.outcome).toMatchObject({ status: 'succeeded' });
  });

  it('records a site rejection and refuses a second completion', () => {
    const history = started();
    history.push(
      ...events(
        decideAttempt(foldAttempt(history), {
          type: 'CompleteLoginSignIn',
          attemptId: 'a1',
          result: { ok: false, reason: 'credentials_rejected' },
        }),
      ),
    );
    expect(types(history)).toEqual(['VaultUseAttemptStarted', 'LoginSignInFailed']);
    expect(
      rejection(
        decideAttempt(foldAttempt(history), {
          type: 'CompleteLoginSignIn',
          attemptId: 'a1',
          result: { ok: true, website: 'github.com' },
        }),
      ),
    ).toBe('ATTEMPT_ALREADY_COMPLETED');
  });

  it('rejects a completion of the wrong use kind', () => {
    const history = started();
    expect(
      rejection(
        decideAttempt(foldAttempt(history), { type: 'CompleteContactFill', attemptId: 'a1', result: { ok: true } }),
      ),
    ).toBe('USE_KIND_MISMATCH');
  });

  it('completes an environment bind, a contact fill and a card charge', () => {
    const run = (
      useKind: 'environment_bind' | 'contact_fill' | 'card_charge',
      itemKind: 'environment_secret' | 'contact' | 'payment_card',
      complete: Parameters<typeof decideAttempt>[1],
      expected: string,
    ) => {
      const history = [
        ...events(
          decideAttempt(undefined, {
            type: 'RequestVaultItemUse',
            attemptId: 'a1',
            sessionId: 's1',
            agentId: 'agent_research',
            itemId: 'i1',
            useKind,
            evidence: { ...liveEvidence, itemKind, grant: { ...liveEvidence.grant!, useKind } },
          }),
        ),
      ];
      history.push(...events(decideAttempt(foldAttempt(history), complete)));
      expect(types(history).at(-1)).toBe(expected);
    };
    run(
      'environment_bind',
      'environment_secret',
      {
        type: 'CompleteEnvironmentSecretBind',
        attemptId: 'a1',
        result: { ok: true, variableName: 'OPENAI_API_KEY', leaseId: 'lease1' },
      },
      'EnvironmentSecretBound',
    );
    run(
      'contact_fill',
      'contact',
      { type: 'CompleteContactFill', attemptId: 'a1', result: { ok: true } },
      'ContactFilled',
    );
    run(
      'card_charge',
      'payment_card',
      { type: 'CompletePaymentCardCharge', attemptId: 'a1', result: { ok: false, reason: 'card_declined' } },
      'PaymentCardChargeFailed',
    );
  });
});
