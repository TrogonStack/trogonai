import type {
  AddContactInput,
  AddedItem,
  AddEnvironmentSecretInput,
  AddLoginInput,
  AddPaymentCardInput,
  AgentDirectoryEntry,
  AgentVaultClient,
  AgentVaultIdentity,
  CardCaptureHandle,
  CardCaptureInput,
  GrantUseInput,
  ReplaceSecretInput,
  RequestUseInput,
} from '../client';
import { decideAttempt, foldAttempt, type AttemptState } from '../domain/attempt';
import type { AttemptCommand, GrantCommand, ItemCommand, VaultCommand } from '../domain/commands';
import type {
  AgentVaultEvent,
  AttemptEvent,
  GrantEvent,
  ItemEvent,
  StoredEvent,
  StreamName,
  VaultEvent,
} from '../domain/events';
import { AgentVaultFault, type Decision } from '../domain/faults';
import { decideGrant, foldGrant, type GrantState } from '../domain/grant';
import { decideItem, foldItem, type ItemState } from '../domain/item';
import { normalizeAddress, type Profile } from '../domain/profile';
import { grantIdFor, useKindOf, vaultIdFor, type Caller, type ItemKind } from '../domain/types';
import { decideVault, foldVault, type VaultState } from '../domain/vault';
import {
  tabCounts,
  toAttemptView,
  toDetail,
  toGrantEntry,
  toListEntry,
  toSummary,
  type AgentVaultSummary,
  type VaultHistoryPage,
  type VaultItemDetail,
  type VaultItemListEntry,
  type VaultUseAttemptView,
  type VaultUseGrantEntry,
} from '../domain/view';
import { SimulatedCardProcessors, SimulatedSecretStore, SimulatedUseProcessors } from './processors';

export const DEMO_PROJECT = 'proj-demo';
export const DEMO_OWNER = 'person_1';

export const demoAgents: readonly AgentDirectoryEntry[] = [
  { agentId: 'agent_research', name: 'Research agent' },
  { agentId: 'agent_ops', name: 'Operations agent' },
  { agentId: 'agent_support', name: 'Support agent' },
];

export interface InMemoryAgentVaultOptions {
  readonly latencyMs?: number;
  readonly clock?: () => Date;
  readonly projectId?: string;
  readonly caller?: Caller;
  readonly agents?: readonly AgentDirectoryEntry[];
  /** Runs between a started attempt and the processor re-check, to model a stale read window. */
  readonly afterUseStarted?: (attemptId: string) => void | Promise<void>;
}

function sleep(milliseconds: number): Promise<void> {
  return milliseconds > 0 ? new Promise((resolve) => setTimeout(resolve, milliseconds)) : Promise.resolve();
}

function newId(prefix: string): string {
  return `${prefix}_${crypto.randomUUID().replaceAll('-', '').slice(0, 12)}`;
}

function accept<E>(decision: Decision<E>): readonly E[] {
  if (!decision.ok) throw decision.fault;
  return decision.events;
}

const DEFAULT_CHARGE_CENTS = 2500;

export class InMemoryAgentVaultClient implements AgentVaultClient {
  private readonly streams: Record<StreamName, Map<string, StoredEvent[]>> = {
    vault: new Map(),
    item: new Map(),
    grant: new Map(),
    attempt: new Map(),
  };
  private sequence = 0;
  private readonly profiles = new Map<string, Profile>();

  readonly secretStore = new SimulatedSecretStore();
  readonly cards = new SimulatedCardProcessors();
  readonly useProcessors = new SimulatedUseProcessors();

  private readonly latencyMs: number;
  private readonly clock: () => Date;
  private readonly projectId: string;
  private readonly caller: Caller;
  private readonly agents: readonly AgentDirectoryEntry[];
  private readonly afterUseStarted: ((attemptId: string) => void | Promise<void>) | undefined;
  private seed: () => Promise<void> = () => Promise.resolve();
  private ready: Promise<void> | undefined;
  private bypassGate = false;

  constructor(options: InMemoryAgentVaultOptions = {}) {
    this.latencyMs = options.latencyMs ?? 0;
    this.clock = options.clock ?? (() => new Date());
    this.projectId = options.projectId ?? DEMO_PROJECT;
    this.caller = options.caller ?? { principalId: DEMO_OWNER, projectAdmin: true };
    this.agents = options.agents ?? demoAgents;
    this.afterUseStarted = options.afterUseStarted;
  }

  seedWith(populate: (client: AgentVaultClient) => Promise<void>): void {
    // Every call the seed makes skips the gate once, so it never waits on itself while
    // other callers wait for it. The flag is read synchronously by the call's first line.
    const viaSeed = new Proxy(this as AgentVaultClient, {
      get: (target, property) => {
        const member = Reflect.get(target, property, target) as unknown;
        if (typeof member !== 'function') return member;
        return (...args: unknown[]) => {
          this.bypassGate = true;
          return (member as (...values: unknown[]) => unknown).apply(target, args);
        };
      },
    });
    this.seed = () => populate(viaSeed);
  }

  /** Test seam: does any custody map in the simulation hold this exact plaintext? */
  custodyHolds(value: string): boolean {
    return this.secretStore.holds(value) || this.cards.holds(value);
  }

  private async pause(): Promise<void> {
    if (this.bypassGate) {
      this.bypassGate = false;
      return;
    }
    this.ready ??= this.seed();
    await this.ready;
    await sleep(this.latencyMs);
  }

  // Event store

  private events<E extends AgentVaultEvent>(stream: StreamName, id: string): E[] {
    return (this.streams[stream].get(id) ?? []).map((stored) => stored.event as E);
  }

  private stored(stream: StreamName, id: string): readonly StoredEvent[] {
    return this.streams[stream].get(id) ?? [];
  }

  private append<E extends AgentVaultEvent>(stream: StreamName, id: string, events: readonly E[]): void {
    const log = this.streams[stream].get(id) ?? [];
    const occurredAt = this.clock();
    for (const event of events) {
      log.push({
        stream,
        streamId: id,
        revision: log.length + 1,
        sequence: ++this.sequence,
        event,
        occurredAt,
        actor: this.caller.principalId,
      });
    }
    this.streams[stream].set(id, log);
  }

  private commit<E extends AgentVaultEvent>(stream: StreamName, id: string, decision: Decision<E>): readonly E[] {
    const events = accept(decision);
    this.append(stream, id, events);
    return events;
  }

  // Stream state

  private get vaultId(): string {
    return vaultIdFor(this.projectId, this.caller.principalId);
  }

  private vaultState(): VaultState | undefined {
    return foldVault(this.events<VaultEvent>('vault', this.vaultId));
  }

  private requireVault(): VaultState {
    const vault = this.vaultState();
    if (!vault) throw new AgentVaultFault('NOT_FOUND', 'Open a vault first.');
    return vault;
  }

  private itemState(itemId: string): ItemState | undefined {
    return foldItem(this.events<ItemEvent>('item', itemId));
  }

  private requireItem(itemId: string): ItemState {
    const item = this.itemState(itemId);
    if (!item) throw new AgentVaultFault('NOT_FOUND', 'The item does not exist.');
    return item;
  }

  private grantState(grantId: string): GrantState | undefined {
    return foldGrant(this.events<GrantEvent>('grant', grantId));
  }

  private attemptState(attemptId: string): AttemptState | undefined {
    return foldAttempt(this.events<AttemptEvent>('attempt', attemptId));
  }

  private get callerIsOwner(): boolean {
    return this.vaultState()?.ownerPrincipalId === this.caller.principalId;
  }

  private agentName(agentId: string): string {
    return this.agents.find((agent) => agent.agentId === agentId)?.name ?? agentId;
  }

  async whoAmI(): Promise<AgentVaultIdentity> {
    await this.pause();
    return { principalId: this.caller.principalId, source: 'session' };
  }

  // Queries

  async getVault(): Promise<AgentVaultSummary | undefined> {
    await this.pause();
    const vault = this.vaultState();
    return vault ? toSummary(vault, this.entries()) : undefined;
  }

  private itemStreamIds(): string[] {
    const vault = this.vaultState();
    return [...this.streams.item.keys()].filter((id) => this.itemState(id)?.vaultId === vault?.vaultId);
  }

  private entries(): VaultItemListEntry[] {
    return this.itemStreamIds()
      .map((id) => ({ item: this.itemState(id)!, createdAt: this.stored('item', id)[0]!.occurredAt }))
      .filter(({ item }) => item.lifecycle !== 'destroyed')
      .map(({ item, createdAt }) => toListEntry(item, this.profileOf(item), createdAt))
      .sort((a, b) => (a.createdAt?.getTime() ?? 0) - (b.createdAt?.getTime() ?? 0));
  }

  private profileOf(item: ItemState): Profile | undefined {
    return item.profileId === undefined ? undefined : this.profiles.get(item.profileId);
  }

  async listItems(): Promise<readonly VaultItemListEntry[]> {
    await this.pause();
    return this.entries();
  }

  async getItem(itemId: string): Promise<VaultItemDetail | undefined> {
    await this.pause();
    const item = this.itemState(itemId);
    if (!item || item.lifecycle === 'destroyed' || item.vaultId !== this.vaultId) return undefined;
    const log = this.stored('item', itemId);
    return toDetail(item, this.profileOf(item), log[0]!.occurredAt, log[log.length - 1]!.occurredAt);
  }

  async listGrants(): Promise<readonly VaultUseGrantEntry[]> {
    await this.pause();
    return this.grantEntries();
  }

  private grantEntries(): VaultUseGrantEntry[] {
    return [...this.streams.grant.keys()]
      .map((grantId) => {
        const grant = this.grantState(grantId)!;
        const item = this.itemState(grant.itemId);
        if (!item || item.vaultId !== this.vaultId) return undefined;
        const log = this.stored('grant', grantId);
        const revoked = log.find((entry) => entry.event.type === 'VaultUseGrantRevoked');
        const label = toListEntry(item, this.profileOf(item), log[0]!.occurredAt).label;
        return toGrantEntry(grant, label, this.agentName(grant.agentId), log[0]!.occurredAt, revoked?.occurredAt);
      })
      .filter((entry): entry is VaultUseGrantEntry => entry !== undefined)
      .sort((a, b) => (b.grantedAt?.getTime() ?? 0) - (a.grantedAt?.getTime() ?? 0));
  }

  async listAttempts(itemId?: string): Promise<readonly VaultUseAttemptView[]> {
    await this.pause();
    return [...this.streams.attempt.keys()]
      .map((attemptId) => {
        const attempt = this.attemptState(attemptId)!;
        const log = this.stored('attempt', attemptId);
        return toAttemptView(
          attempt,
          log[0]!.occurredAt,
          attempt.outcome ? log[log.length - 1]!.occurredAt : undefined,
        );
      })
      .filter((attempt) => itemId === undefined || attempt.itemId === itemId)
      .sort((a, b) => b.startedAt.getTime() - a.startedAt.getTime());
  }

  async listAgents(): Promise<readonly AgentDirectoryEntry[]> {
    await this.pause();
    return this.agents;
  }

  async listHistory(): Promise<VaultHistoryPage> {
    const stored = await this.history();
    return {
      entries: [...stored].reverse().map(({ stream, sequence, event, occurredAt }) => {
        const ids = event as unknown as Record<string, unknown>;
        const text = (key: string) => (typeof ids[key] === 'string' ? (ids[key] as string) : undefined);
        return {
          position: sequence,
          kind: event.type,
          stream,
          occurredAt,
          ...(text('itemId') ? { itemId: text('itemId') } : {}),
          ...(text('grantId') ? { grantId: text('grantId') } : {}),
          ...(text('attemptId') ? { attemptId: text('attemptId') } : {}),
          ...(text('agentId') ? { agentId: text('agentId') } : {}),
          ...(text('useKind') ? { useKind: text('useKind') } : {}),
          ...(text('reason') ? { reason: text('reason') } : {}),
        };
      }),
    };
  }

  async history(): Promise<readonly StoredEvent[]> {
    await this.pause();
    return Object.values(this.streams)
      .flatMap((streams) => [...streams.values()].flat())
      .sort((a, b) => a.sequence - b.sequence);
  }

  // Vault commands

  async openVault(): Promise<AgentVaultSummary> {
    await this.pause();
    const command: VaultCommand = {
      type: 'OpenAgentVault',
      vaultId: this.vaultId,
      projectId: this.projectId,
      caller: this.caller,
    };
    this.commit('vault', this.vaultId, decideVault(this.vaultState(), command));
    return toSummary(this.requireVault(), []);
  }

  async closeVault(): Promise<void> {
    await this.pause();
    this.commit(
      'vault',
      this.vaultId,
      decideVault(this.vaultState(), { type: 'CloseAgentVault', vaultId: this.vaultId, caller: this.caller }),
    );
  }

  // Item commands

  async captureCard(input: CardCaptureInput): Promise<CardCaptureHandle> {
    await this.pause();
    const digits = input.number.replaceAll(/[\s-]/g, '');
    if (!/^\d{12,19}$/.test(digits)) throw new AgentVaultFault('COMMAND_INVALID', 'The card number is not valid.');
    if (!/^\d{3,4}$/.test(input.securityCode))
      throw new AgentVaultFault('COMMAND_INVALID', 'The security code is not valid.');
    if (!Number.isInteger(input.expiryMonth) || input.expiryMonth < 1 || input.expiryMonth > 12) {
      throw new AgentVaultFault('COMMAND_INVALID', 'The expiry month is not valid.');
    }
    if (!Number.isInteger(input.expiryYear) || input.expiryYear < 2000) {
      throw new AgentVaultFault('COMMAND_INVALID', 'The expiry year is not valid.');
    }
    return { handle: this.cards.capture({ ...input, number: digits }) };
  }

  private evidence() {
    return { admitted: true, callerIsOwner: this.callerIsOwner };
  }

  /**
   * Admit the item on the vault stream, then reserve it on its own stream. The reserve
   * decision is dry-run first so an invalid input leaves no event behind.
   */
  private reserve(
    itemId: string,
    kind: ItemKind,
    variableName: string | undefined,
    command: ItemCommand,
    profile: Profile | undefined,
  ): void {
    this.requireVault();
    accept(decideItem(undefined, command));
    this.commit(
      'vault',
      this.vaultId,
      decideVault(this.vaultState(), {
        type: 'AdmitVaultItem',
        vaultId: this.vaultId,
        itemId,
        itemKind: kind,
        ...(variableName === undefined ? {} : { variableName }),
        caller: this.caller,
      }),
    );
    this.commit('item', itemId, decideItem(undefined, command));
    if ('profileId' in command && profile) this.profiles.set(command.profileId, profile);
  }

  private apply(itemId: string, command: ItemCommand): readonly ItemEvent[] {
    return this.commit('item', itemId, decideItem(this.itemState(itemId), command));
  }

  /** The Secret Store write, the stored or aborted fact, and activation. */
  private storeAndActivate(itemId: string, plaintext: string, fault: AgentVaultFault): AddedItem {
    const write = this.secretStore.write(plaintext);
    if (!write.stored) {
      this.apply(itemId, {
        type: 'StoreVaultItemSecret',
        itemId,
        outcome: { stored: false, reason: 'secret_store_unavailable' },
      });
      this.cleanUpAborted(itemId);
      throw fault;
    }
    this.apply(itemId, { type: 'StoreVaultItemSecret', itemId, outcome: write });
    this.apply(itemId, { type: 'ActivateVaultItem', itemId });
    return { itemId, kind: this.requireItem(itemId).kind };
  }

  /** A failed write ends in destruction, as in the event model plot. */
  private cleanUpAborted(itemId: string): void {
    this.destroyNow(itemId);
  }

  private destroyNow(itemId: string): void {
    const item = this.requireItem(itemId);
    this.apply(itemId, { type: 'DestroyVaultItem', itemId, callerIsOwner: this.callerIsOwner });
    this.secretStore.destroy(item.secretRef);
    this.cards.discard(item.card?.processorTokenRef);
    for (const grantId of this.streams.grant.keys()) {
      const grant = this.grantState(grantId);
      if (grant?.itemId === itemId && grant.live) {
        this.commit(
          'grant',
          grantId,
          decideGrant(grant, {
            type: 'RevokeVaultUseGrant',
            grantId,
            callerIsOwner: this.callerIsOwner,
            callerIsAdministrator: false,
          }),
        );
      }
    }
    this.apply(itemId, { type: 'CompleteVaultItemDestruction', itemId });
    this.commit(
      'vault',
      this.vaultId,
      decideVault(this.vaultState(), { type: 'ReleaseVaultItem', vaultId: this.vaultId, itemId }),
    );
  }

  async addLogin(input: AddLoginInput): Promise<AddedItem> {
    await this.pause();
    const itemId = newId('item');
    const profileId = newId('prof');
    this.reserve(
      itemId,
      'login',
      undefined,
      {
        type: 'AddLogin',
        itemId,
        vaultId: this.vaultId,
        profileId,
        websites: input.websites,
        usageHint: input.usageHint,
        evidence: this.evidence(),
      },
      { kind: 'login', username: input.username.trim() },
    );
    return this.storeAndActivate(itemId, input.password, new AgentVaultFault('SECRET_STORE_UNAVAILABLE'));
  }

  async addEnvironmentSecret(input: AddEnvironmentSecretInput): Promise<AddedItem> {
    await this.pause();
    const itemId = newId('item');
    this.reserve(
      itemId,
      'environment_secret',
      input.variableName,
      {
        type: 'AddEnvironmentSecret',
        itemId,
        vaultId: this.vaultId,
        variableName: input.variableName,
        label: input.label,
        usageHint: input.usageHint,
        evidence: this.evidence(),
      },
      undefined,
    );
    return this.storeAndActivate(itemId, input.secretValue, new AgentVaultFault('SECRET_STORE_UNAVAILABLE'));
  }

  async addContact(input: AddContactInput): Promise<AddedItem> {
    await this.pause();
    const itemId = newId('item');
    const profileId = newId('prof');
    this.reserve(
      itemId,
      'contact',
      undefined,
      {
        type: 'AddContact',
        itemId,
        vaultId: this.vaultId,
        profileId,
        usageHint: input.usageHint,
        evidence: this.evidence(),
      },
      {
        kind: 'contact',
        name: input.name.trim(),
        email: input.email.trim(),
        phone: input.phone.trim(),
        address: normalizeAddress(input.address),
      },
    );
    return { itemId, kind: 'contact' };
  }

  async addPaymentCard(input: AddPaymentCardInput): Promise<AddedItem> {
    await this.pause();
    if (!this.cards.hasCapture(input.capture.handle)) {
      throw new AgentVaultFault('COMMAND_INVALID', 'The card capture is no longer available. Capture the card again.');
    }
    const itemId = newId('item');
    const profileId = newId('prof');
    this.reserve(
      itemId,
      'payment_card',
      undefined,
      {
        type: 'AddPaymentCard',
        itemId,
        vaultId: this.vaultId,
        profileId,
        usageHint: input.usageHint,
        evidence: this.evidence(),
      },
      {
        kind: 'payment_card',
        cardholderName: input.cardholderName.trim(),
        nickname: input.nickname.trim(),
        billingAddress: input.billingAddress.trim(),
      },
    );
    const token = this.cards.tokenize(input.capture.handle)!;
    this.apply(itemId, { type: 'TokenizePaymentCard', itemId, ...token });
    const verification = this.cards.verify(token.processorTokenRef, this.clock());
    const events = this.apply(itemId, { type: 'RecordPaymentCardVerification', itemId, outcome: verification });
    if (events.some((event) => event.type === 'PaymentCardRejected')) {
      this.cleanUpAborted(itemId);
      throw new AgentVaultFault('CARD_REJECTED', verification.valid ? undefined : `Reason: ${verification.reason}.`);
    }
    return this.storeAndActivate(itemId, token.processorTokenRef, new AgentVaultFault('SECRET_STORE_UNAVAILABLE'));
  }

  async replaceSecret(input: ReplaceSecretInput): Promise<void> {
    await this.pause();
    const item = this.requireItem(input.itemId);
    const callerIsOwner = this.callerIsOwner;
    if (input.kind === 'capture') {
      if (item.kind !== 'payment_card') throw new AgentVaultFault('COMMAND_INVALID', 'Only a card is re-captured.');
      const token = this.cards.tokenize(input.capture.handle);
      if (!token)
        throw new AgentVaultFault(
          'COMMAND_INVALID',
          'The card capture is no longer available. Capture the card again.',
        );
      const verification = this.cards.verify(token.processorTokenRef, this.clock());
      if (!verification.valid) {
        this.cards.discard(token.processorTokenRef);
        throw new AgentVaultFault('CARD_REJECTED', `Reason: ${verification.reason}.`);
      }
      const write = this.secretStore.write(token.processorTokenRef, item.secretRef);
      if (!write.stored) {
        this.cards.discard(token.processorTokenRef);
        throw new AgentVaultFault('SECRET_STORE_UNAVAILABLE');
      }
      this.apply(item.itemId, {
        type: 'ReplaceVaultItemSecret',
        itemId: item.itemId,
        secretRef: write.secretRef,
        secretVersion: write.secretVersion,
        callerIsOwner,
        card: token,
      });
      this.cards.discard(item.card?.processorTokenRef);
      return;
    }
    if (input.secret === '') throw new AgentVaultFault('COMMAND_INVALID', 'The new secret is required.');
    // Validate before writing, so a rejected replace leaves no orphan version.
    accept(
      decideItem(item, {
        type: 'ReplaceVaultItemSecret',
        itemId: item.itemId,
        secretRef: item.secretRef ?? '',
        secretVersion: (item.secretVersion ?? 0) + 1,
        callerIsOwner,
      }),
    );
    const write = this.secretStore.write(input.secret, item.secretRef);
    if (!write.stored) throw new AgentVaultFault('SECRET_STORE_UNAVAILABLE');
    this.apply(item.itemId, {
      type: 'ReplaceVaultItemSecret',
      itemId: item.itemId,
      secretRef: write.secretRef,
      secretVersion: write.secretVersion,
      callerIsOwner,
    });
  }

  async reviseHint(itemId: string, usageHint: string): Promise<void> {
    await this.pause();
    this.apply(itemId, { type: 'ReviseVaultItemHint', itemId, usageHint, callerIsOwner: this.callerIsOwner });
  }

  async disableItem(itemId: string): Promise<void> {
    await this.pause();
    this.apply(itemId, { type: 'DisableVaultItem', itemId, callerIsOwner: this.callerIsOwner });
  }

  async enableItem(itemId: string): Promise<void> {
    await this.pause();
    this.apply(itemId, { type: 'EnableVaultItem', itemId, callerIsOwner: this.callerIsOwner });
  }

  async destroyItem(itemId: string): Promise<void> {
    await this.pause();
    this.requireItem(itemId);
    this.destroyNow(itemId);
  }

  // Grants

  async grantUse(input: GrantUseInput): Promise<VaultUseGrantEntry> {
    await this.pause();
    const vault = this.requireVault();
    const item = this.requireItem(input.itemId);
    if (!this.agents.some((agent) => agent.agentId === input.agentId)) {
      throw new AgentVaultFault('COMMAND_INVALID', 'The agent is not known in this project.');
    }
    const grantId = grantIdFor(input.itemId, input.agentId, input.useKind);
    const command: GrantCommand = {
      type: 'GrantVaultUse',
      grantId,
      vaultId: vault.vaultId,
      itemId: input.itemId,
      agentId: input.agentId,
      useKind: input.useKind,
      evidence: {
        callerIsOwner: this.callerIsOwner,
        vaultOpen: vault.open,
        itemKind: item.kind,
        itemActive: item.lifecycle === 'active',
      },
    };
    this.commit('grant', grantId, decideGrant(this.grantState(grantId), command));
    return this.grantEntries().find((grant) => grant.grantId === grantId)!;
  }

  async revokeGrant(grantId: string): Promise<void> {
    await this.pause();
    this.commit(
      'grant',
      grantId,
      decideGrant(this.grantState(grantId), {
        type: 'RevokeVaultUseGrant',
        grantId,
        callerIsOwner: this.callerIsOwner,
        callerIsAdministrator: this.caller.projectAdmin,
      }),
    );
  }

  // Agent session use

  async requestUse(input: RequestUseInput): Promise<VaultUseAttemptView> {
    await this.pause();
    const vault = this.requireVault();
    const item = this.requireItem(input.itemId);
    const grantId = grantIdFor(input.itemId, input.agentId, input.useKind);
    const grant = this.grantState(grantId);
    const attemptId = newId('att');
    this.commit(
      'attempt',
      attemptId,
      decideAttempt(undefined, {
        type: 'RequestVaultItemUse',
        attemptId,
        sessionId: input.sessionId,
        agentId: input.agentId,
        itemId: input.itemId,
        useKind: input.useKind,
        ...(input.submit === true ? { submit: true } : {}),
        evidence: {
          grant: grant
            ? { grantId, live: grant.live, agentId: grant.agentId, itemId: grant.itemId, useKind: grant.useKind }
            : undefined,
          itemActive: item.lifecycle === 'active',
          itemKind: item.kind,
          vaultOpen: vault.open,
        },
      }),
    );
    await this.afterUseStarted?.(attemptId);
    this.runProcessor(attemptId, grantId);
    const attempt = this.attemptState(attemptId)!;
    const log = this.stored('attempt', attemptId);
    return toAttemptView(attempt, log[0]!.occurredAt, log[log.length - 1]!.occurredAt);
  }

  /**
   * Trusted processor. It re-reads the grant, item and vault streams before any use
   * (ADR 0119 section 5) and completes the attempt as failed if any of them changed.
   */
  private runProcessor(attemptId: string, grantId: string): void {
    const attempt = this.attemptState(attemptId)!;
    const item = this.requireItem(attempt.itemId);
    const kind = useKindOf[item.kind];
    const grant = this.grantState(grantId);
    const failure = !grant?.live
      ? ('grant_revoked' as const)
      : item.lifecycle !== 'active' || !this.vaultState()?.open
        ? ('item_unavailable' as const)
        : this.useProcessors.takeFailure();
    const commit = (command: AttemptCommand) =>
      this.commit('attempt', attemptId, decideAttempt(this.attemptState(attemptId), command));
    const fail = failure === undefined ? undefined : ({ ok: false, reason: failure } as const);
    switch (kind) {
      case 'login_sign_in':
        commit({
          type: 'CompleteLoginSignIn',
          attemptId,
          result: fail ?? { ok: true, website: item.websites[0] ?? '' },
        });
        return;
      case 'environment_bind':
        commit({
          type: 'CompleteEnvironmentSecretBind',
          attemptId,
          result: fail ?? { ok: true, variableName: item.variableName ?? '', leaseId: this.useProcessors.leaseId() },
        });
        return;
      case 'contact_fill':
        commit({ type: 'CompleteContactFill', attemptId, result: fail ?? { ok: true } });
        return;
      case 'card_charge': {
        const charge = fail ? undefined : this.cards.charge(item.card?.processorTokenRef ?? '', this.clock());
        commit({
          type: 'CompletePaymentCardCharge',
          attemptId,
          result:
            fail ??
            (charge?.charged
              ? { ok: true, processorChargeRef: charge.chargeRef, amount: DEFAULT_CHARGE_CENTS, currency: 'USD' }
              : { ok: false, reason: 'card_declined' }),
        });
        return;
      }
    }
  }

  /** Counts for tests and the shell. */
  async counts() {
    await this.pause();
    return tabCounts(this.entries());
  }
}
