import { createServer, type Server } from 'node:http';
import type { AddressInfo } from 'node:net';

import { create, fromBinary, toBinary } from '@bufbuild/protobuf';
import { anyPack } from '@bufbuild/protobuf/wkt';
import {
  AgentVaultAcceptedSchema,
  AgentVaultQuerySchema,
  AgentVaultRequestSchema,
  ErrorInfoSchema,
  StatusSchema,
} from '@trogonai/proto';
import { afterEach, describe, expect, it } from 'vitest';

import {
  agentVaultBridge,
  agentVaultConfigFromEnv,
  natsServiceRequest,
  subjectPrincipalToken,
  vaultIdFor,
  type AgentVaultBridgeConfig,
  type ServiceReply,
  type ServiceRequest,
} from './agent-vault';

const config: AgentVaultBridgeConfig = {
  natsUrl: 'nats://127.0.0.1:4222',
  principalId: 'alice',
  agents: [{ agentId: 'agent-1', name: 'Agent One' }],
  timeoutMs: 1000,
};

const servers: Server[] = [];
afterEach(() => {
  for (const server of servers.splice(0)) server.close();
});

async function serve(service: ServiceRequest | undefined, cfg?: AgentVaultBridgeConfig | 'none') {
  const bridge = agentVaultBridge(cfg === 'none' ? undefined : (cfg ?? config), service);
  const server = createServer((req, res) => bridge.middleware(req, res, () => res.writeHead(404).end()));
  servers.push(server);
  await new Promise<void>((resolve) => server.listen(0, '127.0.0.1', resolve));
  return `http://127.0.0.1:${(server.address() as AddressInfo).port}`;
}

const refusal = (code: number, reason: string): ServiceReply => ({
  errorCode: String(code),
  data: toBinary(
    StatusSchema,
    create(StatusSchema, {
      code,
      message: 'refused',
      details: [anyPack(ErrorInfoSchema, create(ErrorInfoSchema, { reason, domain: 'trogonai.agent_vault.v1alpha1' }))],
    }),
  ),
});

const openBody = () =>
  toBinary(
    AgentVaultRequestSchema,
    create(AgentVaultRequestSchema, { command: { case: 'openVault', value: { projectId: 'project-1' } } }),
  );

const post = (base: string, route: string, body: BodyInit, contentType = 'application/protobuf') =>
  fetch(`${base}/__console/agent-vault/${route}`, { method: 'POST', headers: { 'Content-Type': contentType }, body });

describe('subject principal', () => {
  it('uses a plain id as is and hashes anything else', () => {
    expect(subjectPrincipalToken('alice')).toBe('alice');
    expect(subjectPrincipalToken('a.b')).toMatch(/^~[A-Za-z0-9_-]{43}$/);
    expect(subjectPrincipalToken('~x')).toMatch(/^~/);
    expect(subjectPrincipalToken('x'.repeat(65))).toMatch(/^~/);
  });

  it('derives the vault id as a UUIDv5 under the service namespace (vector computed independently)', () => {
    expect(vaultIdFor('project-1', 'alice')).toBe('811204f1-c169-5a92-9c7b-e6706fb4d644');
  });
});

describe('configuration', () => {
  it('is absent without a NATS url and demands a principal with one', () => {
    expect(agentVaultConfigFromEnv({})).toBeUndefined();
    expect(() => agentVaultConfigFromEnv({ TROGONAI_AGENT_VAULT_NATS_URL: 'nats://x' })).toThrow();
    expect(
      agentVaultConfigFromEnv({
        TROGONAI_AGENT_VAULT_NATS_URL: 'nats://x',
        TROGONAI_AGENT_VAULT_PRINCIPAL_ID: 'alice',
      }),
    ).toMatchObject({ principalId: 'alice', timeoutMs: 10_000, agents: [] });
  });
});

describe('natsServiceRequest', () => {
  it('sends the protobuf content type and reports the service error header', async () => {
    let seen: { subject: string; type: string | undefined } | undefined;
    const request = natsServiceRequest({
      request: async (subject, _payload, options) => {
        seen = { subject, type: options?.headers?.get('Content-Type') };
        const { headers } = await import('@nats-io/transport-node');
        const h = headers();
        h.set('Nats-Service-Error-Code', '9');
        return { data: new Uint8Array([1]), headers: h } as never;
      },
    });
    await expect(request('s.x', new Uint8Array(), 5)).resolves.toMatchObject({ errorCode: '9' });
    expect(seen).toEqual({ subject: 's.x', type: 'application/protobuf' });
  });
});

describe('bridge', () => {
  it('relays to the configured principal subject and never to a principal in the body', async () => {
    const subjects: string[] = [];
    const base = await serve(async (subject) => {
      subjects.push(subject);
      return { data: toBinary(AgentVaultAcceptedSchema, create(AgentVaultAcceptedSchema, { itemId: 'i-1' })) };
    });
    const hostile = toBinary(
      AgentVaultRequestSchema,
      create(AgentVaultRequestSchema, {
        command: { case: 'openVault', value: { projectId: 'agent_vault.person.mallory' } },
      }),
    );
    const response = await post(base, 'execute', hostile);
    expect(response.status).toBe(200);
    expect(subjects).toEqual(['agent_vault.person.alice.AgentVaultService.Execute']);
    const accepted = fromBinary(AgentVaultAcceptedSchema, new Uint8Array(await response.arrayBuffer()));
    expect(accepted.itemId).toBe('i-1');
  });

  it('strips unknown fields before relaying', async () => {
    let payload: Uint8Array = new Uint8Array();
    const base = await serve(async (_subject, data) => {
      payload = data;
      return { data: new Uint8Array() };
    });
    const withUnknown = new Uint8Array([...openBody(), 0xf8, 0x07, 0x01]);
    await post(base, 'execute', withUnknown);
    expect(Array.from(payload)).toEqual(Array.from(openBody()));
  });

  it('routes queries to the query subject', async () => {
    const subjects: string[] = [];
    const base = await serve(async (subject) => {
      subjects.push(subject);
      return { data: new Uint8Array() };
    });
    const body = toBinary(
      AgentVaultQuerySchema,
      create(AgentVaultQuerySchema, { query: { case: 'vaultSummary', value: { vaultId: 'v' } } }),
    );
    expect((await post(base, 'query', body)).status).toBe(200);
    expect(subjects).toEqual(['agent_vault.person.alice.AgentVaultService.Query']);
  });

  it.each([
    [9, 'VAULT_NOT_OPEN', 409],
    [5, 'VAULT_NOT_FOUND', 404],
    [7, 'PRINCIPAL_UNAUTHORIZED', 403],
    [8, 'OVERLOADED', 429],
    [3, 'COMMAND_INVALID', 400],
  ])('maps service code %i %s to JSON with HTTP %i', async (code, reason, status) => {
    const base = await serve(async () => refusal(code, reason));
    const response = await post(base, 'execute', openBody());
    expect(response.status).toBe(status);
    expect(await response.json()).toEqual({ error: { code, reason, message: 'refused' } });
  });

  it('reports a timeout and an unreachable service', async () => {
    const timeout = await serve(async () => {
      throw Object.assign(new Error('t'), { name: 'TimeoutError' });
    });
    const late = await post(timeout, 'execute', openBody());
    expect(late.status).toBe(504);
    expect(await late.json()).toMatchObject({ error: { reason: 'SERVICE_TIMEOUT' } });

    const down = await serve(async () => {
      throw new Error('connection refused to nats://secret-host');
    });
    const refused = await post(down, 'execute', openBody());
    expect(refused.status).toBe(503);
    const text = await refused.text();
    expect(text).toContain('SERVICE_UNAVAILABLE');
    expect(text).not.toContain('secret-host');
  });

  it('answers 503 when unconfigured', async () => {
    const base = await serve(undefined, 'none');
    const response = await post(base, 'execute', openBody());
    expect(response.status).toBe(503);
  });

  it('rejects a wrong content type, method and garbage body', async () => {
    const base = await serve(async () => ({ data: new Uint8Array() }));
    expect((await post(base, 'execute', openBody(), 'application/json')).status).toBe(415);
    expect((await fetch(`${base}/__console/agent-vault/execute`)).status).toBe(405);
    expect((await post(base, 'execute', new Uint8Array([0xff, 0xff]))).status).toBe(400);
  });

  it('serves the configured identity and refuses a request from another site', async () => {
    const base = await serve(async () => ({ data: new Uint8Array() }));
    const identity = await fetch(`${base}/__console/agent-vault/identity?projectId=project-1`);
    expect(await identity.json()).toEqual({
      principalId: 'alice',
      vaultId: '811204f1-c169-5a92-9c7b-e6706fb4d644',
      agents: [{ agentId: 'agent-1', name: 'Agent One' }],
    });
    const foreign = await fetch(`${base}/__console/agent-vault/identity?projectId=p`, {
      headers: { Origin: 'https://evil.example' },
    });
    expect(foreign.status).toBe(403);
  });
});
