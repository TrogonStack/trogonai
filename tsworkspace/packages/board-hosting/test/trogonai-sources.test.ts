import assert from 'node:assert/strict';
import { test } from 'node:test';

import { envelope, type SyncContext, type SyncFn, SyncProvider } from '@vercel/board/sync';
import { z } from 'zod';

import { trogonBoard } from '../src/index.ts';

const admin = 'vercel:user:provider-admin';
const mount = 'http://localhost:4190/api/board';
const gateway = 'http://localhost:4191/compat/vercel';
const key = 'support';
const host = 'provider-worker';
const permalink = 'https://chat.example.test/archives/C0123ABC/p1730000000000001';
const sourceRequest = z.object({ target: z.string(), message: z.string().nullable().optional() });

class Provider extends SyncProvider {
  reads: { target: string; limit: number; after: string | null }[] = [];
  joins: string[] = [];
  invalid = false;

  constructor(sync: SyncFn, platform = 'slack') {
    super({ platform }, sync);
  }
  async receive(): Promise<never> {
    throw new Error('no webhook');
  }
  async resolveChannel(channel: string): Promise<string> {
    return channel;
  }
  async resolveTarget(): Promise<never> {
    throw new Error('no target request');
  }
  async post(): Promise<never> {
    throw new Error('no message delivery');
  }
  event({ key, event, raw, id }: SyncContext) {
    return envelope(this.platform, key, event, raw, id);
  }
  locate(url: string) {
    return url === permalink ? { thread: 'C0123ABC:1730000000.000001', message: '1730000000.000001' } : null;
  }
  async read(target: string, { limit, after }: { limit: number; after: string | null }) {
    this.reads.push({ target, limit, after });
    return {
      channel: this.invalid ? (null as unknown as string) : 'C0123ABC',
      name: 'support',
      thread: null,
      messages: [
        {
          id: '1730000000.000001',
          thread: 'C0123ABC:1730000000.000001',
          author: 'Alice',
          text: 'release',
          createdAt: null,
          replies: 0,
          files: [],
        },
      ],
      more: false,
      next: null,
    };
  }
  async join(target: string) {
    this.joins.push(target);
    return { channel: 'C0123ABC', name: 'support', joined: true };
  }
}

function fixture(platform = 'slack') {
  const provider = new Provider(async () => undefined, platform);
  const state: {
    allowed: boolean;
    mismatch: boolean;
    credential: string;
    rotateProof: boolean;
    registrationPause?: { entered: () => void; release: Promise<void> };
    sourceOverride?: string;
  } = { allowed: true, mismatch: false, credential: 'connector-fixture', rotateProof: false };
  let resolutions = 0;
  const proofs: string[] = [];
  const messageProofs: (string | null | undefined)[] = [];
  const calls: string[] = [];
  const mounted = trogonBoard({
    url: mount,
    basePath: '/api/board',
    authenticate: () => ({ id: admin, kind: 'person', handle: 'administrator' }),
    sync: { [key]: provider },
    gateway: {
      url: gateway,
      credentialFor: () => 'admin-fixture',
      selfCredential: () => {
        resolutions += 1;
        return state.rotateProof && resolutions > 1 ? 'another-connector-fixture' : state.credential;
      },
      trust: {
        grants: async () => [
          { id: 'manager', principals: [{ kind: 'user', userId: 'provider-admin' }], can: { '*': ['manage'] } },
        ],
      },
      fetch: async (input, init) => {
        const request = new Request(input, init);
        const path = new URL(request.url).pathname.slice('/compat/vercel'.length);
        calls.push(path);
        const authorization = request.headers.get('authorization');
        const connector =
          authorization === 'Bearer connector-fixture' || authorization === 'Bearer another-connector-fixture';
        const connectorOwner = authorization === 'Bearer another-connector-fixture' ? 'another-worker' : host;
        if (path === '/me')
          return Response.json({
            principal: connector ? connectorOwner : admin,
            actor: connector ? connectorOwner : admin,
            profile: null,
            can: { '*': ['read', 'post', 'react', 'label', 'manage'] },
          });
        if (path === '/watchers') {
          assert.ok(connector);
          if (state.registrationPause && connectorOwner === host) {
            state.registrationPause.entered();
            await state.registrationPause.release;
          }
          return Response.json({ owner: connectorOwner, watch: {}, sync: [{ key, platform }] });
        }
        if (path === `/sources/${key}/access`) {
          assert.equal(request.headers.get('authorization'), 'Bearer admin-fixture');
          const provenOwner =
            request.headers.get('x-board-connector-authorization') === 'Bearer another-connector-fixture'
              ? 'another-worker'
              : host;
          const { target, message } = sourceRequest.parse(await request.json());
          proofs.push(target);
          messageProofs.push(message);
          if (!state.allowed)
            return Response.json({ error: { code: 'forbidden', message: 'source access refused' } }, { status: 403 });
          return Response.json({
            principal: admin,
            actor: admin,
            owner: state.mismatch ? 'another-worker' : provenOwner,
            key,
            source: state.sourceOverride ?? (target.includes('#support') ? 'support:#support' : 'support:C0123ABC'),
            channel: 'operations/support',
            target,
            message,
          });
        }
        return Response.json(
          { error: { code: 'not_implemented', message: 'unexpected native route' } },
          { status: 501 },
        );
      },
    },
  });
  return { ...mounted, provider, state, proofs, messageProofs, calls };
}

function read(target: string, suffix = '') {
  return new Request(`${mount}/sources/${key}/read?target=${encodeURIComponent(target)}${suffix}`);
}

test('stock source helpers authorize both identities before invoking the mounted provider', async () => {
  const fixture = fixtureFactory();
  const first = await fixture.GET(read('C0123ABC', '&limit=7&after=previous-page'));
  assert.equal(first.status, 200);
  assert.deepEqual(fixture.provider.reads, [{ target: 'C0123ABC', limit: 7, after: 'previous-page' }]);
  assert.deepEqual(fixture.proofs, ['support:C0123ABC']);
  const joined = await fixture.POST(
    new Request(`${mount}/sources/${key}/join`, {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ target: '#support' }),
    }),
  );
  assert.equal(joined.status, 200);
  assert.deepEqual(fixture.provider.joins, ['#support']);
  assert.equal((await fixture.GET(read(permalink))).status, 200);
  assert.equal(fixture.proofs.at(-1), 'support:C0123ABC:1730000000.000001');
  assert.equal(fixture.provider.reads.at(-1)?.target, permalink);
  assert.ok(!fixture.calls.some((path) => path.includes('/next') || path.includes('/matches')));
  fixture.state.allowed = false;
  assert.equal((await fixture.GET(read('C0123ABC'))).status, 403);
  assert.equal(fixture.provider.reads.length, 2);
  assert.equal(
    (
      await fixture.POST(
        new Request(`${mount}/sources/${key}/join`, {
          method: 'POST',
          headers: { 'content-type': 'application/json' },
          body: JSON.stringify({ target: '#support' }),
        }),
      )
    ).status,
    403,
  );
  assert.equal(fixture.provider.joins.length, 1);
});

const fixtureFactory = fixture;

test('source dispatch checks the proven connector owner and validates provider output', async () => {
  const fixture = fixtureFactory();
  fixture.state.mismatch = true;
  assert.equal((await fixture.GET(read('C0123ABC'))).status, 403);
  assert.equal(fixture.provider.reads.length, 0);
  fixture.state.mismatch = false;
  fixture.provider.invalid = true;
  assert.equal((await fixture.GET(read('C0123ABC'))).status, 502);
  const missing = await fixture.GET(new Request(`${mount}/sources/missing/read?target=C0123ABC`));
  assert.equal(missing.status, 404);
  assert.equal(
    z.object({ error: z.object({ code: z.string() }) }).parse(await missing.json()).error.code,
    'not_synced_here',
  );
});

test('a rotated host with the same connector key cannot use the mounted owner source authority', async () => {
  const duringProof = fixtureFactory();
  duringProof.state.rotateProof = true;
  assert.equal((await duringProof.GET(read('C0123ABC'))).status, 403);
  assert.equal(duringProof.provider.reads.length, 0);
  const later = fixtureFactory();
  assert.equal((await later.GET(read('C0123ABC'))).status, 200);
  later.state.credential = 'another-connector-fixture';
  assert.equal((await later.GET(read('C0123ABC'))).status, 403);
  assert.equal(later.provider.reads.length, 1);
});

function deferred() {
  let resolve: () => void = () => {
    throw new Error('promise is not initialized');
  };
  const promise = new Promise<void>((complete) => {
    resolve = complete;
  });
  return { promise, resolve: () => resolve() };
}

test('concurrent preparation cannot replace an already established connector owner', async () => {
  const fixture = fixtureFactory();
  const entered = deferred();
  const release = deferred();
  fixture.state.registrationPause = { entered: entered.resolve, release: release.promise };
  const first = fixture.GET(read('C0123ABC'));
  await entered.promise;
  fixture.state.credential = 'another-connector-fixture';
  assert.equal((await fixture.GET(read('C0123ABC'))).status, 200);
  release.resolve();
  assert.equal((await first).status, 403);
  assert.equal(
    (await fixture.GET(read('C0123ABC'))).status,
    200,
    'the established owner must survive an older registration',
  );
});

test('source callbacks accept an authoritative opaque thread mapping without inventing a source hierarchy', async () => {
  const f = fixture('generic-chat');
  f.state.sourceOverride = 'support:opaque-source: literal *';
  assert.equal((await f.GET(read('unrelated-thread/42'))).status, 200);
  assert.deepEqual(f.proofs, ['support:unrelated-thread/42']);
  assert.equal(f.provider.reads[0]?.target, 'unrelated-thread/42');
  f.state.sourceOverride = 'another-key:opaque-source';
  assert.equal((await f.GET(read('unrelated-thread/42'))).status, 403);
  assert.equal(f.provider.reads.length, 1);
});

test('opaque permalink proofs include the located message as well as the thread', async () => {
  const f = fixture('generic-chat');
  f.state.sourceOverride = 'support:opaque-source';
  const response = await f.GET(read(permalink));
  assert.equal(response.status, 200);
  assert.deepEqual(f.messageProofs, ['1730000000.000001']);
  assert.equal(f.provider.reads.length, 1);
});
