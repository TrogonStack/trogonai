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

const identity = { principalId: 'alice', vaultId: 'vault-1', agents: [{ agentId: 'agent-1', name: 'Agent One' }] };

interface Call {
  readonly url: string;
  readonly body: Uint8Array | undefined;
  readonly type: string | undefined;
}

function harness(reply: (call: Call) => Response) {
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
      return reply(call);
    },
  });
  return { client, calls };
}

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
    expect(calls.filter((c) => c.body).map((c) => sent(c).command.case)).toEqual([
      'disableItem',
      'enableItem',
      'destroyItem',
      'revokeGrant',
    ]);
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
    await expect(
      client.replaceSecret({ itemId: 'i', kind: 'capture', capture: { handle: 'h' } }),
    ).rejects.toBeInstanceOf(AgentVaultServiceError);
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
    const { client } = harness(() => failure(5, 'VAULT_NOT_FOUND', 404));
    expect(await client.getVault()).toBeUndefined();
    expect(await client.listItems()).toEqual([]);
    expect(await client.listGrants()).toEqual([]);
  });

  it('rejects an item with an unknown lifecycle', async () => {
    const { client } = harness(() =>
      reply({ reply: { case: 'itemList', value: { items: [{ itemId: 'i', kind: 'login', lifecycle: 'weird' }] } } }),
    );
    await expect(client.listItems()).rejects.toMatchObject({ reason: 'MALFORMED_REPLY' });
  });

  it('answers agents from the bridge and history as empty', async () => {
    const { client } = harness(() => accepted({}));
    expect(await client.listAgents()).toEqual(identity.agents);
    expect(await client.history()).toEqual([]);
    expect(await client.listAttempts()).toEqual([]);
  });
});

describe('selectAgentVaultClients', () => {
  it('keeps the fake unless the service is chosen', () => {
    const fake = { forProject: () => undefined as never };
    expect(selectAgentVaultClients(undefined, fake)).toBe(fake);
    expect(selectAgentVaultClients('service', fake)).not.toBe(fake);
  });
});
