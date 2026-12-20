import { create, fromBinary, toBinary } from '@bufbuild/protobuf';
import {
  AgentVaultAcceptedSchema,
  AgentVaultQueryReplySchema,
  AgentVaultQuerySchema,
  AgentVaultRequestSchema,
} from '@trogonai/proto';
import { describe, expect, it } from 'vitest';

import { mintProjectId } from '@/features/projects/domain/project-id';

import { selectAgentVaultClients } from '.';
import { AgentVaultServiceError, isAgentVaultFault } from '../domain/faults';
import { HttpAgentVaultClient } from './http-client';

const identity = { principalId: 'alice', source: 'session', agents: [{ agentId: 'agent-1', name: 'Agent One' }] };

interface Call {
  readonly url: string;
  readonly body: Uint8Array | undefined;
  readonly type: string | undefined;
}

function harness(reply: (call: Call) => Response, mine = true) {
  const calls: Call[] = [];
  const client = new HttpAgentVaultClient(mintProjectId('project-1'), {
    fetch: async (url, init) => {
      const headers = new Headers(init?.headers);
      const call: Call = {
        url,
        body: init?.body ? new Uint8Array(init.body as ArrayBuffer) : undefined,
        type: headers.get('Content-Type') ?? undefined,
      };
      calls.push(call);
      if (url.includes('/identity')) return Response.json(identity);
      if (call.body && url.endsWith('/query')) {
        const query = fromBinary(AgentVaultQuerySchema, call.body);
        if (mine && query.query.case === 'myVault') return summary('vault-1');
      }
      return reply(call);
    },
  });
  return { client, calls };
}

const summary = (vaultId: string, open = true) =>
  new Response(
    toBinary(
      AgentVaultQueryReplySchema,
      create(AgentVaultQueryReplySchema, { reply: { case: 'vaultSummary', value: { vaultId, open } } }),
    ),
  );

const accepted = (value: Parameters<typeof create<typeof AgentVaultAcceptedSchema>>[1]) =>
  new Response(toBinary(AgentVaultAcceptedSchema, create(AgentVaultAcceptedSchema, value)));

const failure = (code: number, reason: string, status: number) =>
  Response.json({ error: { code, reason, message: 'no' } }, { status });

const sent = (call: Call | undefined) => fromBinary(AgentVaultRequestSchema, call!.body!);

describe('HttpAgentVaultClient commands', () => {
  it('encodes addLogin against the bridge vault and omits a blank hint', async () => {
    const { client, calls } = harness(() => accepted({ itemId: 'i-1' }));
    const added = await client.addLogin({
      websites: ['https://example.com'],
      username: 'a',
      password: 'p',
      usageHint: '  ',
    });
    expect(added).toEqual({ itemId: 'i-1', kind: 'login' });
    const call = calls.at(-1);
    expect(call?.url).toBe('/__console/agent-vault/execute');
    expect(call?.type).toBe('application/protobuf');
    const command = sent(call).command;
    expect(command.case).toBe('addLogin');
    expect(command.value).toMatchObject({ vaultId: 'vault-1', username: 'a', websites: ['https://example.com'] });
  });

  it('never names a principal in what it sends', async () => {
    const { client, calls } = harness(() => accepted({}));
    await client.closeVault();
    const text = new TextDecoder().decode(calls.at(-1)!.body!);
    expect(text).not.toContain('alice');
    expect(sent(calls.at(-1)).command.case).toBe('closeVault');
  });

  it('encodes lifecycle commands with the vault and item ids', async () => {
    const { client, calls } = harness(() => accepted({}));
    await client.disableItem('i-1');
    await client.enableItem('i-1');
    await client.destroyItem('i-1');
    await client.revokeGrant('g-1');
    expect(calls.filter((c) => c.url.endsWith('/execute')).map((c) => sent(c).command.case)).toEqual([
      'disableItem',
      'enableItem',
      'destroyItem',
      'revokeGrant',
    ]);
  });

  it('replaces a card by sending only the provider capture handle', async () => {
    const { client, calls } = harness(() => accepted({ itemId: 'i-1' }));
    await client.replaceSecret({ itemId: 'i-1', kind: 'capture', capture: { handle: 'pm_new' } });
    const command = sent(calls.at(-1)).command;
    expect(calls.at(-1)?.url).toBe('/__console/agent-vault/execute');
    expect(command.case).toBe('replacePaymentCard');
    expect(command.value).toMatchObject({ vaultId: 'vault-1', itemId: 'i-1', captureHandle: 'pm_new' });
  });

  it('shows the service refusal of a second replacement with its own reason', async () => {
    const { client } = harness(() => failure(9, 'CARD_REPLACEMENT_PENDING', 409));
    const error = await client
      .replaceSecret({ itemId: 'i-1', kind: 'capture', capture: { handle: 'pm_new' } })
      .catch((e: unknown) => e);
    expect(error).toBeInstanceOf(AgentVaultServiceError);
    expect(error).toMatchObject({ reason: 'CARD_REPLACEMENT_PENDING' });
  });

  it('opens a vault then reads its summary', async () => {
    const { client } = harness((call) =>
      call.url.endsWith('/execute')
        ? accepted({})
        : new Response(
            toBinary(
              AgentVaultQueryReplySchema,
              create(AgentVaultQueryReplySchema, {
                reply: { case: 'vaultSummary', value: { vaultId: 'vault-1', open: true } },
              }),
            ),
          ),
    );
    const vault = await client.openVault();
    expect(vault).toMatchObject({ vaultId: 'vault-1', ownerPrincipalId: 'alice', open: true });
  });

  it('maps service refusals to the faults the UI shows', async () => {
    const { client } = harness(() => failure(9, 'VAULT_HAS_ITEMS', 409));
    const error = await client.closeVault().catch((e: unknown) => e);
    expect(isAgentVaultFault(error)).toBe(true);
    expect(error).toMatchObject({ reason: 'VAULT_HAS_LIVE_ITEMS' });
  });

  it('keeps an unknown service reason as a service error', async () => {
    const { client } = harness(() => failure(9, 'SOMETHING_NEW', 409));
    const error = await client.closeVault().catch((e: unknown) => e);
    expect(error).toBeInstanceOf(AgentVaultServiceError);
    expect(error).toMatchObject({ reason: 'SOMETHING_NEW' });
  });

  it('reports an unreachable bridge', async () => {
    const client = new HttpAgentVaultClient(mintProjectId('project-1'), {
      fetch: async () => {
        throw new Error('offline');
      },
    });
    await expect(client.closeVault()).rejects.toMatchObject({ reason: 'BRIDGE_UNAVAILABLE' });
  });

  it('refuses what the service cannot do', async () => {
    const { client } = harness(() => accepted({}));
    await expect(client.captureCard({} as never)).rejects.toBeInstanceOf(AgentVaultServiceError);
    await expect(client.requestUse({} as never)).rejects.toBeInstanceOf(AgentVaultServiceError);
  });
});

describe('HttpAgentVaultClient queries', () => {
  const reply = (value: Parameters<typeof create<typeof AgentVaultQueryReplySchema>>[1]) =>
    new Response(toBinary(AgentVaultQueryReplySchema, create(AgentVaultQueryReplySchema, value)));

  it('lists items with labels and no secret fields', async () => {
    const { client, calls } = harness(() =>
      reply({
        reply: {
          case: 'itemList',
          value: {
            items: [
              { itemId: 'i-1', kind: 'login', lifecycle: 'active', websites: ['https://a.test'], username: 'bob' },
              { itemId: 'i-2', kind: 'environment_secret', lifecycle: 'active', variableName: 'TOKEN' },
            ],
          },
        },
      }),
    );
    const items = await client.listItems();
    expect(items.map((i) => [i.label, i.secondary])).toEqual([
      ['https://a.test', 'bob'],
      ['TOKEN', 'TOKEN'],
    ]);
    const query = fromBinary(AgentVaultQuerySchema, calls.at(-1)!.body!);
    expect(query.query.case).toBe('listItems');
  });

  it('treats a missing vault as empty', async () => {
    const { client } = harness(() => failure(5, 'NOT_FOUND', 404), false);
    expect(await client.getVault()).toBeUndefined();
    expect(await client.listItems()).toEqual([]);
    expect(await client.listGrants()).toEqual([]);
    expect(await client.listAttempts()).toEqual([]);
    expect((await client.listHistory()).entries).toEqual([]);
  });

  it('rejects an item with an unknown lifecycle', async () => {
    const { client } = harness(() =>
      reply({ reply: { case: 'itemList', value: { items: [{ itemId: 'i', kind: 'login', lifecycle: 'weird' }] } } }),
    );
    await expect(client.listItems()).rejects.toMatchObject({ reason: 'MALFORMED_REPLY' });
  });

  it('names the signed-in person from the bridge', async () => {
    const { client } = harness(() => accepted({}));
    expect(await client.whoAmI()).toEqual({ principalId: 'alice', source: 'session' });
  });

  it('turns a signed-out bridge into a SIGNED_OUT fault, and sees a later sign-in', async () => {
    let signedIn = false;
    const client = new HttpAgentVaultClient(mintProjectId('project-1'), {
      fetch: async () =>
        signedIn
          ? Response.json(identity)
          : Response.json(
              { error: { code: 16, reason: 'SIGNED_OUT', message: 'Sign in to use the Agent Vault.' } },
              { status: 401 },
            ),
    });
    await expect(client.whoAmI()).rejects.toMatchObject({ kind: 'domain', reason: 'SIGNED_OUT' });
    signedIn = true;
    expect(await client.whoAmI()).toEqual({ principalId: 'alice', source: 'session' });
  });

  it('rejects an identity without a source', async () => {
    const client = new HttpAgentVaultClient(mintProjectId('project-1'), {
      fetch: async () => Response.json({ principalId: 'alice', agents: [] }),
    });
    await expect(client.whoAmI()).rejects.toBeInstanceOf(AgentVaultServiceError);
  });

  it('answers agents from the bridge', async () => {
    const { client } = harness(() => accepted({}));
    expect(await client.listAgents()).toEqual(identity.agents);
  });

  it('asks the service for the vault of the project instead of deriving its id', async () => {
    const { client, calls } = harness(() => accepted({}));
    await client.closeVault();
    const lookup = fromBinary(AgentVaultQuerySchema, calls.find((c) => c.url.endsWith('/query'))!.body!);
    expect(lookup.query).toMatchObject({ case: 'myVault', value: { projectId: 'project-1' } });
    expect(sent(calls.at(-1)).command.value).toMatchObject({ vaultId: 'vault-1' });
  });

  it('lists attempts with agent names, failure reasons and timestamps', async () => {
    const { client, calls } = harness(() =>
      reply({
        reply: {
          case: 'attemptList',
          value: {
            attempts: [
              {
                attemptId: 'a-1',
                useKind: 'login_sign_in',
                status: 'failed',
                failureReason: 'credentials_rejected',
                itemId: 'i-1',
                agentId: 'agent-1',
                startedAt: { seconds: 1_700_000_000n },
                finishedAt: { seconds: 1_700_000_060n },
              },
              {
                attemptId: 'a-2',
                useKind: 'card_charge',
                status: 'started',
                itemId: 'i-2',
                agentId: 'agent-x',
                startedAt: { seconds: 1_700_000_100n },
              },
            ],
          },
        },
      }),
    );
    const attempts = await client.listAttempts('i-1');
    expect(attempts[0]).toMatchObject({
      attemptId: 'a-1',
      status: 'failed',
      reason: 'credentials_rejected',
      agentName: 'Agent One',
      startedAt: new Date(1_700_000_000_000),
      completedAt: new Date(1_700_000_060_000),
    });
    expect(attempts[1]).toMatchObject({ status: 'started', agentId: 'agent-x' });
    expect(attempts[1]?.completedAt).toBeUndefined();
    const last = fromBinary(AgentVaultQuerySchema, calls.at(-1)!.body!);
    expect(last.query).toMatchObject({ case: 'listAttempts', value: { vaultId: 'vault-1', itemId: 'i-1' } });
  });

  it('rejects an attempt with a failure reason the console does not know', async () => {
    const { client } = harness(() =>
      reply({
        reply: {
          case: 'attemptList',
          value: { attempts: [{ attemptId: 'a', useKind: 'login_sign_in', status: 'failed', failureReason: 'weird' }] },
        },
      }),
    );
    await expect(client.listAttempts()).rejects.toMatchObject({ reason: 'MALFORMED_REPLY' });
  });

  it('pages the vault history newest first', async () => {
    const { client, calls } = harness(() =>
      reply({
        reply: {
          case: 'vaultHistory',
          value: {
            entries: [
              {
                position: 7n,
                kind: 'VaultUseGranted',
                stream: 'grant',
                itemId: 'i-1',
                grantId: 'g-1',
                agentId: 'agent-1',
                occurredAt: { seconds: 1_700_000_000n },
              },
              { position: 6n, kind: 'LoginReserved', stream: 'item', itemId: 'i-1' },
            ],
            nextPageToken: 'tok-2',
          },
        },
      }),
    );
    const page = await client.listHistory('tok-1');
    expect(page.nextPageToken).toBe('tok-2');
    expect(page.entries.map((e) => [e.position, e.kind, e.stream])).toEqual([
      [7, 'VaultUseGranted', 'grant'],
      [6, 'LoginReserved', 'item'],
    ]);
    expect(page.entries[0]).toMatchObject({ grantId: 'g-1', occurredAt: new Date(1_700_000_000_000) });
    const query = fromBinary(AgentVaultQuerySchema, calls.at(-1)!.body!);
    expect(query.query).toMatchObject({ case: 'listVaultHistory', value: { vaultId: 'vault-1', pageToken: 'tok-1' } });
  });

  it('maps the view timestamps', async () => {
    const { client } = harness((call) =>
      fromBinary(AgentVaultQuerySchema, call.body!).query.case === 'listItems'
        ? reply({ reply: { case: 'itemList', value: { items: [] } } })
        : reply({
            reply: {
              case: 'grantList',
              value: {
                grants: [
                  {
                    grantId: 'g',
                    itemId: 'i',
                    agentId: 'agent-1',
                    useKind: 'login_sign_in',
                    live: false,
                    grantedAt: { seconds: 10n },
                    revokedAt: { seconds: 20n },
                  },
                ],
              },
            },
          }),
    );
    const [grant] = await client.listGrants();
    expect(grant).toMatchObject({ grantedAt: new Date(10_000), revokedAt: new Date(20_000), live: false });
  });
});

describe('selectAgentVaultClients', () => {
  it('keeps the fake unless the service is chosen', () => {
    const fake = { forProject: () => undefined as never };
    expect(selectAgentVaultClients(undefined, fake)).toBe(fake);
    expect(selectAgentVaultClients('service', fake)).not.toBe(fake);
  });
});
