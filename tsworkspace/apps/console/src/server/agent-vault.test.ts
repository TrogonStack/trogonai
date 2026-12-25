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
  type AgentVaultBridgeConfig,
  type ServiceReply,
  type ServiceRequest,
  type SessionLookup,
  relaySessionLookup,
} from './agent-vault';

const config: AgentVaultBridgeConfig = {
  natsUrl: 'nats://127.0.0.1:4222',
  principalOverride: 'alice',
  agents: [{ agentId: 'agent-1', name: 'Agent One' }],
  timeoutMs: 1000,
};

const servers: Server[] = [];
afterEach(() => {
  for (const server of servers.splice(0)) server.close();
});

async function serve(
  service: ServiceRequest | undefined,
  cfg?: AgentVaultBridgeConfig | 'none',
  lookup?: SessionLookup,
) {
  const bridge = agentVaultBridge(cfg === 'none' ? undefined : (cfg ?? config), service, lookup);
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
});

describe('configuration', () => {
  it('is absent without a NATS url and demands a session source or an explicit override with one', () => {
    expect(agentVaultConfigFromEnv({})).toBeUndefined();
    expect(() => agentVaultConfigFromEnv({ TROGONAI_AGENT_VAULT_NATS_URL: 'nats://x' })).toThrow(
      /SESSION_URL must name the Console relay/,
    );
    expect(
      agentVaultConfigFromEnv({
        TROGONAI_AGENT_VAULT_NATS_URL: 'nats://x',
        TROGONAI_AGENT_VAULT_SESSION_URL: 'https://console.example/',
      }),
    ).toMatchObject({ sessionUrl: 'https://console.example', timeoutMs: 10_000, agents: [] });
    expect(
      agentVaultConfigFromEnv({
        TROGONAI_AGENT_VAULT_NATS_URL: 'nats://x',
        TROGONAI_AGENT_VAULT_PRINCIPAL_ID: 'alice',
      }),
    ).toMatchObject({ principalOverride: 'alice', timeoutMs: 10_000, agents: [] });
  });

  it('refuses an override combined with a session source, and a session url that is not an origin', () => {
    const base = { TROGONAI_AGENT_VAULT_NATS_URL: 'nats://x' };
    expect(() =>
      agentVaultConfigFromEnv({
        ...base,
        TROGONAI_AGENT_VAULT_PRINCIPAL_ID: 'alice',
        TROGONAI_AGENT_VAULT_SESSION_URL: 'https://console.example',
      }),
    ).toThrow(/cannot be combined/);
    for (const bad of ['not a url', 'https://console.example/auth', 'https://console.example/?x=1']) {
      expect(() => agentVaultConfigFromEnv({ ...base, TROGONAI_AGENT_VAULT_SESSION_URL: bad })).toThrow();
    }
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

  it('serves the local-override identity and refuses a request from another site', async () => {
    const base = await serve(async () => ({ data: new Uint8Array() }));
    const identity = await fetch(`${base}/__console/agent-vault/identity`);
    expect(await identity.json()).toEqual({
      principalId: 'alice',
      source: 'local-override',
      agents: [{ agentId: 'agent-1', name: 'Agent One' }],
    });
    const foreign = await fetch(`${base}/__console/agent-vault/identity`, {
      headers: { Origin: 'https://evil.example' },
    });
    expect(foreign.status).toBe(403);
  });
});

describe('signed-in person', () => {
  const sessionConfig: AgentVaultBridgeConfig = {
    natsUrl: 'nats://127.0.0.1:4222',
    sessionUrl: 'https://console.example',
    agents: [],
    timeoutMs: 1000,
  };
  const signedIn =
    (principalId: string, subject = principalId): SessionLookup =>
    async () => ({ principalId, subject, source: 'session' });
  const signedOut: SessionLookup = async () => undefined;
  const accepted = async () => ({
    data: toBinary(AgentVaultAcceptedSchema, create(AgentVaultAcceptedSchema, { itemId: 'i-1' })),
  });

  it('addresses the vault as the signed-in person', async () => {
    const subjects: string[] = [];
    const base = await serve(
      async (subject) => {
        subjects.push(subject);
        return accepted();
      },
      sessionConfig,
      signedIn('bob'),
    );
    expect((await post(base, 'execute', openBody())).status).toBe(200);
    expect(subjects).toEqual(['agent_vault.person.bob.AgentVaultService.Execute']);
    const identity = await fetch(`${base}/__console/agent-vault/identity`);
    expect(await identity.json()).toEqual({ principalId: 'bob', source: 'session', agents: [] });
  });

  it('refuses every request with 401 SIGNED_OUT and reaches NATS for none of them', async () => {
    let reached = 0;
    const base = await serve(
      async () => {
        reached += 1;
        return accepted();
      },
      sessionConfig,
      signedOut,
    );
    for (const route of ['execute', 'query']) {
      const response = await post(base, route, openBody());
      expect(response.status).toBe(401);
      expect(await response.json()).toMatchObject({ error: { code: 16, reason: 'SIGNED_OUT' } });
    }
    const identity = await fetch(`${base}/__console/agent-vault/identity`);
    expect(identity.status).toBe(401);
    expect(await identity.json()).toMatchObject({ error: { reason: 'SIGNED_OUT' } });
    expect(reached).toBe(0);
  });

  it('asks again on every request, so a sign-out takes effect at once', async () => {
    let live = true;
    const subjects: string[] = [];
    const base = await serve(
      async (subject) => {
        subjects.push(subject);
        return accepted();
      },
      sessionConfig,
      async () => (live ? { principalId: 'bob', subject: 'bob', source: 'session' } : undefined),
    );
    expect((await post(base, 'execute', openBody())).status).toBe(200);
    live = false;
    expect((await post(base, 'execute', openBody())).status).toBe(401);
    expect(subjects).toHaveLength(1);
  });

  it('reports an unreachable sign-in service as unavailable, never as signed out or as somebody', async () => {
    const base = await serve(accepted, sessionConfig, async () => {
      throw new Error('boom');
    });
    const response = await post(base, 'execute', openBody());
    expect(response.status).toBe(503);
    expect(await response.json()).toMatchObject({ error: { reason: 'SERVICE_UNAVAILABLE' } });
  });

  it('hashes a subject that is not a plain token', async () => {
    const subjects: string[] = [];
    const base = await serve(
      async (subject) => {
        subjects.push(subject);
        return accepted();
      },
      sessionConfig,
      signedIn('a.b', subjectPrincipalToken('a.b')),
    );
    await post(base, 'execute', openBody());
    expect(subjects[0]).toMatch(/^agent_vault\.person\.~[A-Za-z0-9_-]{43}\.AgentVaultService\.Execute$/);
  });

  it('refuses without a lookup source when the bridge has no configuration', async () => {
    const base = await serve(accepted, 'none');
    expect((await post(base, 'execute', openBody())).status).toBe(503);
  });
});

describe('relaySessionLookup', () => {
  const sessionCookie = '__Host-trogon_console=opaque';
  const headersWith = (cookie: string | undefined) => ({ cookie });

  function relay(reply: () => Response) {
    const seen: { url: string; init: RequestInit | undefined }[] = [];
    const lookup = relaySessionLookup('https://console.example', async (url, init) => {
      seen.push({ url: String(url), init });
      return reply();
    });
    return { lookup, seen };
  }

  it('forwards only the session cookie with the relay origin and reads the person', async () => {
    const { lookup, seen } = relay(() => Response.json({ principalId: 'alice', subject: 'alice' }));
    const person = await lookup(headersWith(`theme=dark; ${sessionCookie}; other=1`));
    expect(person).toEqual({ principalId: 'alice', subject: 'alice', source: 'session' });
    expect(seen).toHaveLength(1);
    expect(seen[0]?.url).toBe('https://console.example/auth/session');
    expect(seen[0]?.init?.method).toBe('POST');
    expect(seen[0]?.init?.headers).toEqual({
      Cookie: sessionCookie,
      Origin: 'https://console.example',
      Accept: 'application/json',
    });
  });

  it('is signed out without a session cookie, without asking the relay', async () => {
    const { lookup, seen } = relay(() => Response.json({}));
    expect(await lookup(headersWith(undefined))).toBeUndefined();
    expect(await lookup(headersWith('theme=dark'))).toBeUndefined();
    expect(await lookup(headersWith(`${sessionCookie}; ${sessionCookie}`))).toBeUndefined();
    expect(seen).toHaveLength(0);
  });

  it('treats a 401 as signed out and any other failure as an error', async () => {
    expect(await relay(() => new Response(null, { status: 401 })).lookup(headersWith(sessionCookie))).toBeUndefined();
    await expect(relay(() => new Response(null, { status: 403 })).lookup(headersWith(sessionCookie))).rejects.toThrow();
    await expect(relay(() => new Response(null, { status: 500 })).lookup(headersWith(sessionCookie))).rejects.toThrow();
    await expect(
      relay(() => Response.json({ principalId: 'alice' })).lookup(headersWith(sessionCookie)),
    ).rejects.toThrow();
  });
});
