import {
  create,
  fromBinary,
  toBinary,
  type DescMessage,
  type MessageInitShape,
  type MessageShape,
} from '@bufbuild/protobuf';
import {
  AgentVaultAcceptedSchema,
  AgentVaultQueryReplySchema,
  AgentVaultQuerySchema,
  AgentVaultRequestSchema,
  type AgentVaultAccepted,
  type AgentVaultQueryReply,
  type ItemView,
} from '@trogonai/proto';

import type { ProjectId } from '@/features/projects/domain/project-id';

import type {
  AddContactInput,
  AddedItem,
  AddEnvironmentSecretInput,
  AddLoginInput,
  AddPaymentCardInput,
  AgentDirectoryEntry,
  AgentVaultClient,
  AgentVaultClients,
  CardCaptureHandle,
  CardCaptureInput,
  GrantUseInput,
  ReplaceSecretInput,
  RequestUseInput,
} from '../client';
import type { StoredEvent } from '../domain/events';
import { AgentVaultServiceError, isAgentVaultFault } from '../domain/faults';
import { profileFields, type Profile } from '../domain/profile';
import { itemKinds, useKinds, type ItemKind, type ItemLifecycle } from '../domain/types';
import {
  type AgentVaultSummary,
  type VaultItemDetail,
  type VaultItemListEntry,
  type VaultUseAttemptView,
  type VaultUseGrantEntry,
} from '../domain/view';
import { toAgentVaultError } from './errors';
import {
  agentVaultBridgePath,
  parseBridgeError,
  parseBridgeIdentity,
  protobufContentType,
  type BridgeIdentity,
} from './wire';

type Fetch = (input: string, init?: RequestInit) => Promise<Response>;

export interface HttpAgentVaultOptions {
  /** Defaults to the page's `fetch`. */
  readonly fetch?: Fetch;
  /** Defaults to `/__console/agent-vault`. */
  readonly basePath?: string;
}

type Request = MessageInitShape<typeof AgentVaultRequestSchema>;

const lifecycles: readonly ItemLifecycle[] = [
  'reserved',
  'secret_stored',
  'active',
  'disabled',
  'write_aborted',
  'destruction_scheduled',
  'destroyed',
];

function malformed(what: string): AgentVaultServiceError {
  return new AgentVaultServiceError(
    'MALFORMED_REPLY',
    `The Agent Vault service sent ${what} this console cannot read.`,
  );
}

function oneOf<T extends string>(values: readonly T[], value: string, what: string): T {
  const found = values.find((candidate) => candidate === value);
  if (found === undefined) throw malformed(what);
  return found;
}

/** Fields a person left blank are not sent, so the service sees them as absent. */
function present(text: string): string | undefined {
  return text.trim() === '' ? undefined : text;
}

function label(view: ItemView, kind: ItemKind): string {
  const named = view.displayLabel.trim();
  switch (kind) {
    case 'login':
      return named || view.websites[0] || 'Login';
    case 'payment_card':
      return view.cardNickname.trim() || (view.lastFour ? `Card ending ${view.lastFour}` : 'Card');
    case 'contact':
      return named || view.contactFullName.trim() || 'Contact';
    case 'environment_secret':
      return named || view.variableName || 'Environment secret';
  }
}

function secondary(view: ItemView, kind: ItemKind): string {
  switch (kind) {
    case 'login':
      return view.username;
    case 'payment_card': {
      if (!view.lastFour || !view.expiryMonth || !view.expiryYear) return '';
      const month = String(view.expiryMonth).padStart(2, '0');
      const year = String(view.expiryYear % 100).padStart(2, '0');
      return `Ending ${view.lastFour}, expires ${month}/${year}`;
    }
    case 'contact':
      return view.contactEmail.trim();
    case 'environment_secret':
      return view.variableName;
  }
}

function listEntry(view: ItemView): VaultItemListEntry {
  const kind = oneOf(itemKinds, view.kind, 'an item kind');
  return {
    itemId: view.itemId,
    kind,
    lifecycle: oneOf(lifecycles, view.lifecycle, 'an item lifecycle'),
    label: label(view, kind),
    secondary: secondary(view, kind),
    usageHint: view.usageHint,
    websites: view.websites,
    ...(view.variableName ? { variableName: view.variableName } : {}),
    ...(view.lastFour ? { lastFour: view.lastFour } : {}),
    ...(view.expiryMonth ? { expiryMonth: view.expiryMonth } : {}),
    ...(view.expiryYear ? { expiryYear: view.expiryYear } : {}),
  };
}

function profileOf(view: ItemView, kind: ItemKind): Profile | undefined {
  switch (kind) {
    case 'login':
      return { kind: 'login', username: view.username };
    case 'payment_card':
      return {
        kind: 'payment_card',
        cardholderName: view.cardholderName,
        nickname: view.cardNickname,
        billingAddress: view.billingAddress,
      };
    case 'contact':
      return {
        kind: 'contact',
        name: view.contactFullName,
        email: view.contactEmail,
        phone: view.contactPhone,
        address: view.contactAddress,
      };
    case 'environment_secret':
      return undefined;
  }
}

function detail(view: ItemView): VaultItemDetail {
  const entry = listEntry(view);
  return {
    ...entry,
    profile: profileFields(profileOf(view, entry.kind)),
    ...(view.secretVersion ? { secretVersion: view.secretVersion } : {}),
  };
}

/**
 * Agent Vault over the console's bridge. It sends the service's protobuf
 * messages and reads its replies; the bridge names the caller, so this client
 * never does. A value a person types goes out in the one request that carries
 * it and is kept nowhere. Nothing the service returns holds a secret.
 *
 * The service has no query for attempt history, an event history, a card
 * capture or an agent session, so those answer empty or refuse (see each
 * method).
 */
export class HttpAgentVaultClient implements AgentVaultClient {
  private readonly send: Fetch;
  private readonly base: string;
  private identity: Promise<BridgeIdentity> | undefined;

  constructor(
    private readonly projectId: ProjectId,
    options: HttpAgentVaultOptions = {},
  ) {
    this.send = options.fetch ?? ((input, init) => fetch(input, init));
    this.base = options.basePath ?? agentVaultBridgePath;
  }

  private async fail(response: Response): Promise<never> {
    let body: unknown;
    try {
      body = await response.json();
    } catch {
      body = undefined;
    }
    const error = parseBridgeError(body);
    if (error) throw toAgentVaultError(error);
    throw new AgentVaultServiceError('BRIDGE_UNAVAILABLE', 'The Agent Vault bridge did not answer as expected.');
  }

  private who(): Promise<BridgeIdentity> {
    this.identity ??= (async () => {
      let response: Response;
      try {
        response = await this.send(`${this.base}/identity?projectId=${encodeURIComponent(this.projectId)}`, {
          headers: { Accept: 'application/json' },
        });
      } catch {
        throw new AgentVaultServiceError('BRIDGE_UNAVAILABLE', 'The Agent Vault bridge could not be reached.');
      }
      if (!response.ok) return this.fail(response);
      const identity = parseBridgeIdentity(await response.json().catch(() => undefined));
      if (!identity) throw malformed('an identity');
      return identity;
    })().catch((error: unknown) => {
      this.identity = undefined;
      throw error;
    });
    return this.identity;
  }

  private async call<I extends DescMessage, O extends DescMessage>(
    route: 'execute' | 'query',
    input: I,
    value: MessageInitShape<I>,
    output: O,
  ): Promise<MessageShape<O>> {
    let response: Response;
    try {
      response = await this.send(`${this.base}/${route}`, {
        method: 'POST',
        headers: { 'Content-Type': protobufContentType, Accept: protobufContentType },
        body: toBinary(input, create(input, value)) as BodyInit,
      });
    } catch {
      throw new AgentVaultServiceError('BRIDGE_UNAVAILABLE', 'The Agent Vault bridge could not be reached.');
    }
    if (!response.ok) return this.fail(response);
    try {
      return fromBinary(output, new Uint8Array(await response.arrayBuffer()), { readUnknownFields: false });
    } catch {
      throw malformed('a reply');
    }
  }

  private execute(command: Request['command']): Promise<AgentVaultAccepted> {
    return this.call('execute', AgentVaultRequestSchema, { command }, AgentVaultAcceptedSchema);
  }

  private query(query: MessageInitShape<typeof AgentVaultQuerySchema>['query']): Promise<AgentVaultQueryReply> {
    return this.call('query', AgentVaultQuerySchema, { query }, AgentVaultQueryReplySchema);
  }

  /** A query on a vault nobody has opened is empty, not a failure. */
  private async queryOrMissing(
    query: MessageInitShape<typeof AgentVaultQuerySchema>['query'],
  ): Promise<AgentVaultQueryReply | undefined> {
    try {
      return await this.query(query);
    } catch (error) {
      if (isAgentVaultFault(error) && error.reason === 'NOT_FOUND') return undefined;
      throw error;
    }
  }

  private async items(): Promise<readonly ItemView[]> {
    const { vaultId } = await this.who();
    const reply = await this.queryOrMissing({
      case: 'listItems',
      value: { vaultId, kind: '', search: '' },
    });
    if (!reply) return [];
    if (reply.reply.case !== 'itemList') throw malformed('an unexpected reply');
    return reply.reply.value.items;
  }

  async getVault(): Promise<AgentVaultSummary | undefined> {
    const { vaultId, principalId } = await this.who();
    const reply = await this.queryOrMissing({ case: 'vaultSummary', value: { vaultId } });
    if (!reply) return undefined;
    if (reply.reply.case !== 'vaultSummary') throw malformed('an unexpected reply');
    const { open, counts } = reply.reply.value;
    return {
      vaultId,
      projectId: this.projectId,
      ownerPrincipalId: principalId,
      open,
      counts: {
        all: counts?.all ?? 0,
        login: counts?.logins ?? 0,
        payment_card: counts?.paymentCards ?? 0,
        contact: counts?.contacts ?? 0,
        environment_secret: counts?.environmentSecrets ?? 0,
      },
    };
  }

  async listItems(): Promise<readonly VaultItemListEntry[]> {
    return (await this.items()).map(listEntry);
  }

  async getItem(itemId: string): Promise<VaultItemDetail | undefined> {
    const { vaultId } = await this.who();
    const reply = await this.queryOrMissing({ case: 'getItem', value: { vaultId, itemId } });
    if (!reply) return undefined;
    if (reply.reply.case !== 'item') throw malformed('an unexpected reply');
    return detail(reply.reply.value);
  }

  async listGrants(): Promise<readonly VaultUseGrantEntry[]> {
    const { vaultId, agents } = await this.who();
    const reply = await this.queryOrMissing({ case: 'listGrants', value: { vaultId, itemId: '' } });
    if (!reply) return [];
    if (reply.reply.case !== 'grantList') throw malformed('an unexpected reply');
    const labels = new Map((await this.items()).map((item) => [item.itemId, listEntry(item).label]));
    const names = new Map(agents.map((agent) => [agent.agentId, agent.name]));
    return reply.reply.value.grants.map((grant) => ({
      grantId: grant.grantId,
      itemId: grant.itemId,
      itemLabel: labels.get(grant.itemId) ?? grant.itemId,
      agentId: grant.agentId,
      agentName: names.get(grant.agentId) ?? grant.agentId,
      useKind: oneOf(useKinds, grant.useKind, 'a use kind'),
      live: grant.live,
    }));
  }

  /** The service answers one attempt by id and lists none, so there is no history to show. */
  async listAttempts(): Promise<readonly VaultUseAttemptView[]> {
    return [];
  }

  async listAgents(): Promise<readonly AgentDirectoryEntry[]> {
    return (await this.who()).agents;
  }

  /** The service has no event history query. */
  async history(): Promise<readonly StoredEvent[]> {
    return [];
  }

  async openVault(): Promise<AgentVaultSummary> {
    await this.execute({ case: 'openVault', value: { projectId: this.projectId } });
    const vault = await this.getVault();
    if (!vault) throw malformed('no vault after opening it');
    return vault;
  }

  async closeVault(): Promise<void> {
    const { vaultId } = await this.who();
    await this.execute({ case: 'closeVault', value: { vaultId } });
  }

  /** Cards are captured by the Card Capture Processor, which the console cannot reach yet. */
  captureCard(_input: CardCaptureInput): Promise<CardCaptureHandle> {
    return Promise.reject(
      new AgentVaultServiceError('CARD_CAPTURE_UNAVAILABLE', 'Card capture is not available through the service yet.'),
    );
  }

  private async added(command: Request['command'], kind: ItemKind): Promise<AddedItem> {
    const accepted = await this.execute(command);
    if (!accepted.itemId) throw malformed('no item id');
    return { itemId: accepted.itemId, kind };
  }

  async addLogin(input: AddLoginInput): Promise<AddedItem> {
    const { vaultId } = await this.who();
    const usageHint = present(input.usageHint);
    return this.added(
      {
        case: 'addLogin',
        value: {
          vaultId,
          username: input.username,
          password: input.password,
          websites: [...input.websites],
          ...(usageHint === undefined ? {} : { usageHint }),
        },
      },
      'login',
    );
  }

  async addPaymentCard(input: AddPaymentCardInput): Promise<AddedItem> {
    const { vaultId } = await this.who();
    const billingAddress = present(input.billingAddress);
    const usageHint = present(input.usageHint);
    return this.added(
      {
        case: 'addPaymentCard',
        value: {
          vaultId,
          captureHandle: input.capture.handle,
          nickname: input.nickname,
          cardholderName: input.cardholderName,
          ...(billingAddress === undefined ? {} : { billingAddress }),
          ...(usageHint === undefined ? {} : { usageHint }),
        },
      },
      'payment_card',
    );
  }

  async addContact(input: AddContactInput): Promise<AddedItem> {
    const { vaultId } = await this.who();
    const usageHint = present(input.usageHint);
    return this.added(
      {
        case: 'addContact',
        value: {
          vaultId,
          displayLabel: input.name,
          fields: {
            ...(present(input.name) === undefined ? {} : { fullName: input.name }),
            ...(present(input.email) === undefined ? {} : { email: input.email }),
            ...(present(input.phone) === undefined ? {} : { phone: input.phone }),
            ...(present(input.address) === undefined ? {} : { address: input.address }),
          },
          ...(usageHint === undefined ? {} : { usageHint }),
        },
      },
      'contact',
    );
  }

  async addEnvironmentSecret(input: AddEnvironmentSecretInput): Promise<AddedItem> {
    const { vaultId } = await this.who();
    const label = present(input.label);
    const usageHint = present(input.usageHint);
    return this.added(
      {
        case: 'addEnvironmentSecret',
        value: {
          vaultId,
          variableName: input.variableName,
          value: input.secretValue,
          ...(label === undefined ? {} : { label }),
          ...(usageHint === undefined ? {} : { usageHint }),
        },
      },
      'environment_secret',
    );
  }

  async replaceSecret(input: ReplaceSecretInput): Promise<void> {
    if (input.kind === 'capture') {
      throw new AgentVaultServiceError(
        'CARD_CAPTURE_UNAVAILABLE',
        'Replacing a card is not available through the service yet.',
      );
    }
    const { vaultId } = await this.who();
    await this.execute({ case: 'replaceSecret', value: { vaultId, itemId: input.itemId, value: input.secret } });
  }

  async reviseHint(itemId: string, usageHint: string): Promise<void> {
    const { vaultId } = await this.who();
    await this.execute({ case: 'reviseHint', value: { vaultId, itemId, usageHint } });
  }

  async disableItem(itemId: string): Promise<void> {
    const { vaultId } = await this.who();
    await this.execute({ case: 'disableItem', value: { vaultId, itemId } });
  }

  async enableItem(itemId: string): Promise<void> {
    const { vaultId } = await this.who();
    await this.execute({ case: 'enableItem', value: { vaultId, itemId } });
  }

  async destroyItem(itemId: string): Promise<void> {
    const { vaultId } = await this.who();
    await this.execute({ case: 'destroyItem', value: { vaultId, itemId } });
  }

  async grantUse(input: GrantUseInput): Promise<VaultUseGrantEntry> {
    const { vaultId } = await this.who();
    const accepted = await this.execute({
      case: 'grantUse',
      value: { vaultId, itemId: input.itemId, agentId: input.agentId },
    });
    const granted = (await this.listGrants()).find((grant) => grant.grantId === accepted.grantId);
    if (!granted) throw malformed('no grant after granting');
    return granted;
  }

  async revokeGrant(grantId: string): Promise<void> {
    const { vaultId } = await this.who();
    await this.execute({ case: 'revokeGrant', value: { vaultId, grantId } });
  }

  /** The service authorizes a use only for the agent that holds the grant, never for the person at this console. */
  requestUse(_input: RequestUseInput): Promise<VaultUseAttemptView> {
    return Promise.reject(
      new AgentVaultServiceError('AGENT_PRINCIPAL_REQUIRED', 'Only the agent that holds a grant can request its use.'),
    );
  }
}

export function createHttpAgentVaultClients(options: HttpAgentVaultOptions = {}): AgentVaultClients {
  const clients = new Map<ProjectId, HttpAgentVaultClient>();
  return {
    forProject(projectId) {
      let client = clients.get(projectId);
      if (!client) {
        client = new HttpAgentVaultClient(projectId, options);
        clients.set(projectId, client);
      }
      return client;
    },
  };
}
