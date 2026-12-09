import assert from 'node:assert/strict';
import { test } from 'node:test';

import { board } from '@vercel/board';
import { envelope, type SyncContext, type SyncFn, SyncProvider } from '@vercel/board/sync';
import { z } from 'zod';

import { trogonAiBackend, trogonBoard } from '../src/index.ts';
import { routes } from '../src/trogonai-routes.ts';

const mountUrl = 'http://localhost:4110/api/board';
const gatewayUrl = 'http://localhost:4111/compat/vercel';
const writer = 'vercel:user:fixture-writer';
const reader = 'vercel:user:fixture-reader';
const requestBody = z.object({ text: z.string() });
const postView = z.object({ message: requestBody.extend({ author: z.object({ principal: z.string() }) }) });

class FixtureProvider extends SyncProvider {
  constructor(sync: SyncFn) {
    super({ platform: 'slack' }, sync);
  }
  async receive(): Promise<never> {
    throw new Error('no provider webhook is used');
  }
  async resolveChannel(channel: string): Promise<string> {
    return channel;
  }
  async resolveTarget(): Promise<never> {
    throw new Error('no provider target is resolved');
  }
  async post(): Promise<never> {
    throw new Error('no provider request is made');
  }
  event({ key, event, raw, id }: SyncContext) {
    return envelope(this.platform, key, event, raw, id);
  }
}

function request(path: string, actor?: string, text?: string, scope?: string): Request {
  const headers = new Headers();
  if (actor) headers.set('x-fixture-actor', actor);
  if (text !== undefined) headers.set('content-type', 'application/json');
  if (scope !== undefined) headers.set('x-board-can', scope);
  return new Request(mountUrl + path, {
    method: text === undefined ? 'GET' : 'POST',
    headers,
    body: text === undefined ? undefined : JSON.stringify({ channel: 'release', text }),
  });
}

test('trogonBoard mounts stock handlers with caller scope and authorized JetStream middleware', async () => {
  let writerCanPost = true;
  let mismatch = false;
  let writes = 0;
  const seen: string[] = [];
  const mounted = trogonBoard({
    gateway: {
      url: gatewayUrl,
      credentialFor: ({ identity }) =>
        identity.principal.id === writer || mismatch ? 'writer-fixture' : 'reader-fixture',
      trust: {
        grants: async () => [
          {
            id: 'writer',
            principals: [{ kind: 'user', userId: 'fixture-writer' }],
            can: { release: writerCanPost ? ['read', 'post'] : ['read'] },
          },
          { id: 'reader', principals: [{ kind: 'user', userId: 'fixture-reader' }], can: { release: ['read'] } },
        ],
      },
      fetch: async (input, init) => {
        const forwarded = new Request(input, init);
        const url = new URL(forwarded.url);
        assert.equal(url.origin, new URL(gatewayUrl).origin);
        assert.equal(forwarded.redirect, 'error');
        const principal = forwarded.headers.get('authorization') === 'Bearer writer-fixture' ? writer : reader;
        const can = forwarded.headers.get('x-board-can') === 'release=read,post' ? ['read', 'post'] : ['read'];
        assert.deepEqual(
          [...forwarded.headers.keys()].filter((key) => key === 'x-fixture-actor'),
          [],
        );
        if (url.pathname.endsWith('/me'))
          return Response.json({
            principal,
            actor: principal,
            kind: 'person',
            handle: 'fixture',
            name: 'fixture',
            avatar: null,
            profile: null,
            expiresAt: null,
            can: { release: can },
          });
        if (forwarded.method === 'GET') return Response.json({ messages: [], cursor: '0' });
        if (!can.includes('post'))
          return Response.json({ error: { code: 'forbidden', message: 'cannot post' } }, { status: 403 });
        writes += 1;
        const { text } = requestBody.parse(await forwarded.json());
        return Response.json({ message: { id: 'msg-fixture', text, author: { principal } } }, { status: 201 });
      },
    },
    url: mountUrl,
    basePath: '/api/board',
    authenticate: ({ headers }) => {
      const actor = headers.get('x-fixture-actor');
      return actor === writer || actor === reader ? { id: actor, kind: 'person', handle: 'fixture' } : null;
    },
    middleware: [
      async ({ author, write, next }) => {
        seen.push(author.id);
        await next({ text: `screened: ${write.text}` });
      },
    ],
  });

  assert.equal(mounted.GET, mounted.team.fetch);
  assert.equal(mounted.POST, mounted.team.fetch);
  assert.equal(typeof mounted.backend.runWatchers, 'function');
  assert.equal((await mounted.POST(request('/messages', undefined, 'invalid'))).status, 401);
  const result = await mounted.POST(request('/messages', writer, 'release'));
  assert.equal(result.status, 201);
  assert.deepEqual(postView.parse(await result.json()).message, {
    text: 'screened: release',
    author: { principal: writer },
  });
  assert.deepEqual(seen, [writer]);
  assert.equal(writes, 1);
  assert.equal((await mounted.GET(request('/messages?channel=release', reader))).status, 200);
  assert.equal((await mounted.POST(request('/messages', writer, 'restricted', 'release=read'))).status, 403);
  writerCanPost = false;
  assert.equal((await mounted.POST(request('/messages', writer, 'stale access'))).status, 403);
  mismatch = true;
  assert.equal((await mounted.GET(request('/messages?channel=release', reader))).status, 403);
  assert.deepEqual(seen, [writer]);
  assert.equal(writes, 1);
});

test('stock self handle maps derived post IDs to stable native keys', async () => {
  const calls: string[] = [];
  const backend = trogonAiBackend({
    url: gatewayUrl,
    trust: { grants: async () => [] },
    credentialFor: () => null,
    selfCredential: (caller) => {
      assert.equal(caller.self, 'Worker');
      return 'writer-fixture';
    },
    fetch: async (input, init) => {
      const forwarded = new Request(input, init);
      const url = new URL(forwarded.url);
      assert.equal(forwarded.headers.get('x-board-profile'), 'Worker');
      assert.equal(forwarded.headers.get('x-board-can'), 'release=read,post');
      if (url.pathname.endsWith('/me')) {
        return Response.json({ principal: writer, actor: `${writer}+worker` });
      }
      if (url.pathname.endsWith('/messages')) {
        assert.equal(forwarded.method, 'POST');
        calls.push(z.object({ id: z.string() }).parse(await forwarded.json()).id);
        return Response.json({ message: { id: 'message-fixture', text: 'release' } }, { status: 201 });
      }
      assert.equal(forwarded.method, 'GET');
      assert.ok(url.pathname.startsWith('/compat/vercel/posts/'));
      calls.push(decodeURIComponent(url.pathname.slice('/compat/vercel/posts/'.length)));
      return Response.json({ message: { id: 'message-fixture', text: 'release' } });
    },
  });
  const team = board({ backend }).as('Worker', { can: { release: ['read', 'post'] } });

  assert.equal((await team.post('release', { text: 'release', id: 'test-once' })).id, 'message-fixture');
  assert.equal((await team.posted('test-once')).id, 'message-fixture');
  assert.equal(calls.length, 2);
  assert.match(calls[0] ?? '', /^key:vercel:user:fixture-writer:[0-9a-f]{32}$/);
  assert.equal(calls[0], calls[1]);
});

test('a stock Board binding receives its connector inbox through the native worker', async () => {
  const received: Array<{ id: string; key: string; channel: string; raw: unknown }> = [];
  const acknowledgments: unknown[] = [];
  let mismatch = false;
  let pass = 0;
  let lookups = 0;
  const mounted = trogonBoard({
    url: mountUrl,
    basePath: '/api/board',
    sync: {
      support: new FixtureProvider((sync) => {
        assert.equal(sync.direction, 'in');
        received.push({ id: sync.event.id, key: sync.key, channel: sync.channel ?? '', raw: sync.event.raw });
      }),
    },
    gateway: {
      url: gatewayUrl,
      credentialFor: () => null,
      selfCredential: (caller) =>
        mismatch && caller.origin.via?.kind === 'engine' ? 'different-fixture' : 'connector-fixture',
      trust: { grants: async () => [] },
      fetch: async (input, init) => {
        const forwarded = new Request(input, init);
        const url = new URL(forwarded.url);
        if (url.pathname.endsWith('/me')) {
          const principal = forwarded.headers.get('authorization') === 'Bearer connector-fixture' ? writer : reader;
          return Response.json({ principal, actor: principal, profile: null });
        }
        if (url.pathname.endsWith('/watchers')) {
          const registered = z
            .object({
              watch: z.record(z.string(), z.unknown()),
              sync: z.array(z.object({ key: z.string(), platform: z.string() })),
            })
            .parse(await forwarded.json());
          assert.deepEqual(registered, { watch: {}, sync: [{ key: 'support', platform: 'slack' }] });
          return Response.json({ owner: writer, ...registered });
        }
        if (url.pathname.endsWith('/inbox/support/next')) {
          pass += 1;
          return Response.json({
            items: [
              {
                id: `fixture-inbox-${pass}`,
                key: 'support',
                thread: `support:C0123:thread-${pass}`,
                lease: 'fixture-lease',
                attempt: 0,
                event: {
                  kind: 'deleted',
                  channel: 'support:C0123',
                  thread: `support:C0123:thread-${pass}`,
                  subthread: null,
                  message: '1730000000.000002',
                },
                raw: { platform: 'event' },
              },
            ],
          });
        }
        if (url.pathname.endsWith('/sync/find')) {
          assert.equal(url.searchParams.get('thread'), `support:C0123:thread-${pass}`);
          lookups += 1;
          return Response.json({ thread: null, message: null });
        }
        if (url.pathname.endsWith(`/inbox/support/fixture-inbox-${pass}/ack`)) {
          acknowledgments.push(await forwarded.json());
          return Response.json({ ok: true });
        }
        assert.equal(url.pathname, '/compat/vercel/watchers/matches');
        return Response.json({ matches: [] });
      },
    },
  });

  assert.equal(await mounted.backend.runWatchers(), 1);
  assert.deepEqual(received, [{ id: 'fixture-inbox-1', key: 'support', channel: 'C0123', raw: { platform: 'event' } }]);
  assert.deepEqual(acknowledgments, [{ lease: 'fixture-lease' }]);

  mismatch = true;
  assert.equal(await mounted.backend.runWatchers(), 1);
  assert.equal(lookups, 1);
  assert.equal(received.length, 1);
  assert.deepEqual(acknowledgments, [
    { lease: 'fixture-lease' },
    { lease: 'fixture-lease', error: 'connector callback failed' },
  ]);
});

test('mounted discovery names the app and its bound connectors for requests and its own handle', async (t) => {
  const previous = { project: process.env.VERCEL_PROJECT_ID, team: process.env.VERCEL_ORG_ID };
  process.env.VERCEL_PROJECT_ID = 'prj_app_fixture';
  process.env.VERCEL_ORG_ID = 'team_app_fixture';
  try {
    let nativeSync: Array<{ key: string; platform: string }> = [];
    const native = {
      version: 'native-fixture',
      url: gatewayUrl,
      audience: 'native-audience',
      team_id: 'team_gateway_fixture',
      project_id: 'prj_gateway_fixture',
      wake_by_path: true,
    };
    const mounted = trogonBoard({
      url: mountUrl,
      basePath: '/api/board',
      sync: { support: new FixtureProvider(() => {}) },
      gateway: {
        url: gatewayUrl,
        credentialFor: () => {
          throw new Error('discovery must not resolve a caller credential');
        },
        trust: { grants: async () => [] },
        fetch: async (input, init) => {
          const request = new Request(input, init);
          assert.equal(request.url, `${gatewayUrl}/`);
          assert.equal(request.headers.has('authorization'), false);
          return Response.json({ ...native, sync: nativeSync });
        },
      },
    });
    await t.test('the public route retains app identity and lists its connectors', async () => {
      const response = await mounted.GET(request('/'));
      assert.equal(response.status, 200);
      const publicDiscovery = z
        .object({
          url: z.string(),
          audience: z.string(),
          project_id: z.string(),
          team_id: z.string(),
          sync: z.array(z.object({ key: z.string(), platform: z.string() })),
        })
        .parse(await response.json());
      assert.equal(publicDiscovery.url, mountUrl);
      assert.equal(publicDiscovery.audience, mountUrl);
      assert.equal(publicDiscovery.project_id, 'prj_app_fixture');
      assert.equal(publicDiscovery.team_id, 'team_app_fixture');
      assert.deepEqual(publicDiscovery.sync, [{ key: 'support', platform: 'slack' }]);
    });
    await t.test('the own handle reports app metadata and native capabilities', async () => {
      assert.deepEqual(await mounted.team.discovery(), {
        ...native,
        url: mountUrl,
        audience: mountUrl,
        project_id: 'prj_app_fixture',
        team_id: 'team_app_fixture',
        sync: [{ key: 'support', platform: 'slack' }],
      });
    });
    await t.test('local connector keys override native registrations', async () => {
      nativeSync = [
        { key: 'support', platform: 'previous' },
        { key: 'another', platform: 'slack' },
      ];
      assert.deepEqual((await mounted.team.discovery()).sync, [
        { key: 'support', platform: 'slack' },
        { key: 'another', platform: 'slack' },
      ]);
    });
  } finally {
    if (previous.project === undefined) delete process.env.VERCEL_PROJECT_ID;
    else process.env.VERCEL_PROJECT_ID = previous.project;
    if (previous.team === undefined) delete process.env.VERCEL_ORG_ID;
    else process.env.VERCEL_ORG_ID = previous.team;
  }
});

test('an unknown app URL preserves native discovery identity without recursive lookup', async () => {
  const previous = {
    url: process.env.VERCEL_URL,
    production: process.env.VERCEL_PROJECT_PRODUCTION_URL,
  };
  delete process.env.VERCEL_URL;
  delete process.env.VERCEL_PROJECT_PRODUCTION_URL;
  try {
    const native = {
      version: 'native-fixture',
      url: gatewayUrl,
      audience: 'native-audience',
      team_id: 'team_gateway_fixture',
      project_id: 'prj_gateway_fixture',
      sync: [],
    };
    let requests = 0;
    const mounted = trogonBoard({
      basePath: '/api/board',
      gateway: {
        url: gatewayUrl,
        credentialFor: () => null,
        trust: { grants: async () => [] },
        fetch: async () => {
          requests += 1;
          assert.equal(requests, 1, 'discovery must not resolve the mount through its own handle');
          return Response.json(native);
        },
      },
    });
    assert.deepEqual(await mounted.team.discovery(), native);
    assert.equal(requests, 1);
  } finally {
    if (previous.url === undefined) delete process.env.VERCEL_URL;
    else process.env.VERCEL_URL = previous.url;
    if (previous.production === undefined) delete process.env.VERCEL_PROJECT_PRODUCTION_URL;
    else process.env.VERCEL_PROJECT_PRODUCTION_URL = previous.production;
  }
});

test('TrogonAI wire routes match the stock mount OpenAPI contract', async () => {
  const backend = trogonAiBackend({
    url: gatewayUrl,
    credentialFor: () => null,
    trust: { grants: async () => [] },
    fetch: () => Promise.reject(new Error('OpenAPI must be served by the stock SDK mount')),
  });
  const mounted = board({ backend, basePath: '/api/board', url: mountUrl });
  const response = await mounted.fetch(request('/openapi.json'));
  assert.equal(response.status, 200);
  const operation = z.object({ operationId: z.string() });
  const contract = z.object({
    paths: z.record(z.string(), z.record(z.string().regex(/^(get|post)$/), operation)),
  });
  // The SDK serves these routes itself without calling a Backend method.
  const sdkRoutes = new Set(['avatar', 'openapi', 'sync', 'wake', 'webhook']);
  const expected = Object.entries(contract.parse(await response.json()).paths)
    .flatMap(([path, methods]) =>
      Object.entries(methods).map(([verb, { operationId }]) => [operationId, verb.toUpperCase(), path]),
    )
    .filter(([operationId]) => !sdkRoutes.has(operationId))
    .sort();
  const actual = Object.entries(routes)
    .map(([operationId, { method, path }]) => [operationId, method, path.replace(/:(\w+)/g, '{$1}')])
    .sort();
  assert.deepEqual(actual, expected);
});
