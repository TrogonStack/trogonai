import assert from 'node:assert/strict';
import { test } from 'node:test';

import { envelope, type SyncContext, type SyncFn, SyncProvider } from '@vercel/board/sync';
import { z } from 'zod';

import { trogonBoard } from '../src/index.ts';

const user = 'vercel:user:helper-reader';
const owner = 'helper-connector';
const key = 'support';
const mount = 'http://localhost:4290/api/board';
const native = 'http://localhost:4291/compat/vercel';
const id = 'thr-01jd0000000000000000000000';
const target = 'support:C0123ABC';
const external = 'support:C0123ABC:1730000000.000001';
const permalink = 'https://chat.example.test/archives/C0123ABC/p1730000000000001';
const helperRequest = z.object({ id: z.string(), action: z.enum(['read', 'typing']) });
const linkRequest = z.object({ key: z.string(), thread: z.string(), message: z.string().nullable() });

class Provider extends SyncProvider {
  private readonly location: string;
  typed: { thread: string; latest: string | null; status: string | undefined }[] = [];
  links: { thread: string; message: string }[] = [];

  constructor(sync: SyncFn, location = 'C0123ABC:1730000000.000001') {
    super({ platform: 'slack' }, sync);
    this.location = location;
  }
  async receive(): Promise<never> {
    throw new Error('no webhook');
  }
  async resolveChannel(channel: string) {
    return channel;
  }
  async resolveTarget(): Promise<never> {
    throw new Error('no target resolution');
  }
  async post(): Promise<never> {
    throw new Error('no delivery');
  }
  event({ key, event, raw, id }: SyncContext) {
    return envelope(this.platform, key, event, raw, id);
  }
  locate(url: string) {
    return url === permalink ? { thread: this.location, message: 'external/root' } : null;
  }
  async url(thread: string, message: string) {
    this.links.push({ thread, message });
    return permalink;
  }
  async startTyping(thread: string, latest: string | null, status?: string) {
    this.typed.push({ thread, latest, status });
  }
}

function fixture(second = false) {
  const provider = new Provider(async () => undefined);
  const state = {
    read: true,
    post: true,
    ownerMismatch: false,
    invalid: false,
    optIn: true,
    hiddenFirst: false,
    absentFirst: false,
    registrationAllowed: true,
    registered: true,
  };
  const calls: string[] = [];
  const message = {
    id,
    thread: id,
    channel: 'operations/support',
    text: 'native root',
    deleted: false,
    origin: null,
    undelivered: {},
  };
  const mounted = trogonBoard({
    url: mount,
    basePath: '/api/board',
    authenticate: () => ({ id: user, kind: 'person', handle: 'reader' }),
    sync: {
      [key]: provider,
      ...(second ? { secondary: new Provider(async () => undefined, 'C9999XYZ:1730000000.000002') } : {}),
    },
    gateway: {
      url: native,
      credentialFor: () => 'user-fixture',
      selfCredential: () => 'connector-fixture',
      trust: {
        grants: async () => [
          { id: 'reader', principals: [{ kind: 'user', userId: 'helper-reader' }], can: { '*': ['manage'] } },
        ],
      },
      fetch: async (input, init) => {
        const request = new Request(input, init);
        const path = new URL(request.url).pathname.slice('/compat/vercel'.length);
        calls.push(path);
        const own = request.headers.get('authorization') === 'Bearer connector-fixture';
        if (path === '/me')
          return Response.json({
            principal: own ? owner : user,
            actor: own ? owner : user,
            profile: null,
            can: { '*': ['read', 'post', 'react', 'label', 'manage'] },
          });
        if (path === '/watchers') {
          const registration = {
            owner,
            watch: {},
            sync: [{ key, platform: 'slack' }, ...(second ? [{ key: 'secondary', platform: 'slack' }] : [])],
          };
          if (request.method === 'GET') return Response.json({ watchers: state.registered ? [registration] : [] });
          if (!state.registrationAllowed)
            return Response.json(
              { error: { code: 'forbidden', message: 'registration unavailable' } },
              { status: 403 },
            );
          return Response.json(registration);
        }
        const denied = () =>
          Response.json({ error: { code: 'message_not_found', message: 'message unavailable' } }, { status: 404 });
        if (path === '/helpers/thread') {
          assert.equal(own, false);
          assert.equal(request.headers.get('x-board-connector-authorization'), 'Bearer connector-fixture');
          const parsed = helperRequest.parse(await request.json());
          assert.equal(parsed.id, id);
          if (!state.read) return denied();
          if (!state.registered)
            return Response.json(
              { error: { code: 'forbidden', message: 'registration unavailable' } },
              { status: 403 },
            );
          const scope = request.headers.get('x-board-can');
          if (
            parsed.action === 'typing' &&
            (!state.post || (scope !== null && !scope.includes('post') && !scope.includes('manage')))
          )
            return Response.json({ error: { code: 'forbidden', message: 'cannot post' } }, { status: 403 });
          return Response.json({
            principal: user,
            actor: user,
            owner: state.ownerMismatch ? 'another-host' : owner,
            message: id,
            thread: id,
            channel: 'operations/support',
            targets: state.optIn ? [target] : [],
            external: state.optIn ? { [target]: external } : {},
            copies: state.invalid
              ? []
              : state.optIn
                ? { [target]: { thread: external, message: 'external/root' } }
                : {},
            undelivered: {},
          });
        }
        if (path === '/helpers/linked') {
          assert.equal(own, false);
          assert.equal(request.headers.get('x-board-connector-authorization'), 'Bearer connector-fixture');
          const body = await request.json();
          const ordered = z.object({ locations: z.array(linkRequest) }).safeParse(body);
          const candidates = ordered.success ? ordered.data.locations : [linkRequest.parse(body)];
          const found = candidates.find(
            (candidate) =>
              (candidate.key === key && candidate.thread === external && !state.absentFirst) ||
              (second && candidate.key === 'secondary' && candidate.thread === 'secondary:C9999XYZ:1730000000.000002'),
          );
          if (!found || !state.read || !state.optIn || (state.hiddenFirst && found.key === key)) return denied();
          return Response.json({
            principal: user,
            actor: user,
            owner: state.ownerMismatch ? 'another-host' : owner,
            key: found.key,
            thread: id,
            message: state.invalid ? null : id,
          });
        }
        if (path === `/messages/${id}`)
          return state.read ? Response.json({ message, replies: [], cursor: '1' }) : denied();
        if (path === `/sync/threads/${id}`) {
          assert.equal(own, true);
          return Response.json({
            root: id,
            thread: id,
            channel: 'operations/support',
            targets: state.optIn ? [target] : [],
            external: state.optIn ? { [target]: external } : {},
          });
        }
        return Response.json(
          { error: { code: 'not_implemented', message: 'unexpected native helper route' } },
          { status: 501 },
        );
      },
    },
  });
  return { ...mounted, provider, state, calls };
}

function typing(scope?: string) {
  return new Request(`${mount}/messages/${id}/typing`, {
    method: 'POST',
    headers: { 'content-type': 'application/json', ...(scope ? { 'x-board-can': scope } : {}) },
    body: JSON.stringify({ status: 'Reviewing' }),
  });
}

test('stock typing uses current native Read and Post before calling the mounted provider', async () => {
  const f = fixture();
  const result = await f.POST(typing());
  assert.equal(result.status, 200);
  assert.deepEqual(await result.json(), { targets: [external] });
  assert.deepEqual(f.provider.typed, [{ thread: 'C0123ABC:1730000000.000001', latest: null, status: 'Reviewing' }]);
  f.state.post = false;
  assert.equal((await f.POST(typing())).status, 403);
  assert.equal(f.provider.typed.length, 1);
  f.state.post = true;
  assert.equal((await f.POST(typing('operations/support=read'))).status, 403);
  assert.equal(f.provider.typed.length, 1);
});

test('stock synced uses native copy records and mounted provider links with read access', async () => {
  const f = fixture();
  const response = await f.GET(new Request(`${mount}/messages/${id}/sync`));
  assert.equal(response.status, 200);
  assert.deepEqual(await response.json(), {
    targets: [{ target, key, thread: external, message: 'external/root', url: permalink, undelivered: null }],
  });
  assert.deepEqual(f.provider.links, [{ thread: 'C0123ABC:1730000000.000001', message: 'external/root' }]);
  f.state.read = false;
  assert.equal((await f.GET(new Request(`${mount}/messages/${id}/sync`))).status, 404);
  assert.equal(f.provider.links.length, 1);
});

test('stock linked resolves recorded copies and then renders the current user-visible native thread', async () => {
  const f = fixture();
  const request = () => new Request(`${mount}/links?url=${encodeURIComponent(permalink)}`);
  const result = await f.GET(request());
  assert.equal(result.status, 200);
  assert.equal(z.object({ message: z.object({ id: z.string() }) }).parse(await result.json()).message.id, id);
  assert.equal(f.provider.links.length, 0);
  assert.equal(f.provider.typed.length, 0);
  f.state.read = false;
  assert.equal((await f.GET(request())).status, 404);
});

test('helper identity proofs and current source opt-in fence provider callbacks', async () => {
  const f = fixture();
  f.state.ownerMismatch = true;
  assert.equal((await f.POST(typing())).status, 403);
  assert.equal(f.provider.typed.length, 0);
  f.state.ownerMismatch = false;
  f.state.optIn = false;
  assert.deepEqual(await (await f.POST(typing())).json(), { targets: [] });
  assert.equal(f.provider.typed.length, 0);
  f.state.optIn = true;
  f.state.invalid = true;
  assert.equal((await f.GET(new Request(`${mount}/messages/${id}/sync`))).status, 502);
  assert.equal(f.provider.links.length, 0);
});

test('linked preserves ordered inverse selection across hidden and genuinely absent mappings', async () => {
  const f = fixture(true);
  const request = () => new Request(`${mount}/links?url=${encodeURIComponent(permalink)}`);
  f.state.hiddenFirst = true;
  assert.equal(
    (await f.GET(request())).status,
    404,
    'an existing unreadable inverse must stop lookup rather than expose another mapping',
  );
  f.state.hiddenFirst = false;
  f.state.absentFirst = true;
  assert.equal((await f.GET(request())).status, 200, 'a genuinely absent inverse permits the next recorded mapping');
});

test('read helpers preserve opted-out status without rewriting or restoring connector registration', async () => {
  const f = fixture();
  const request = () => new Request(`${mount}/messages/${id}/sync`);
  assert.equal((await f.GET(request())).status, 200);
  const linkCount = f.provider.links.length;
  f.state.registrationAllowed = false;
  f.state.optIn = false;
  const optedOut = await f.GET(request());
  assert.equal(optedOut.status, 200);
  assert.deepEqual(await optedOut.json(), { targets: [] });
  assert.equal(f.provider.links.length, linkCount);
  f.state.registered = false;
  assert.equal((await f.GET(request())).status, 403);
  assert.equal(f.provider.links.length, linkCount);
  assert.equal(f.calls.filter((path) => path === '/helpers/thread').length, 3);
});
