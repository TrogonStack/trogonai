import assert from 'node:assert/strict';
import { test } from 'node:test';
import { setTimeout } from 'node:timers/promises';

import type { InboxItem, Protocol, SelfCaller } from '@vercel/board';
import { envelope, type SyncContext, type SyncFn, SyncProvider } from '@vercel/board/sync';
import { z } from 'zod';

import { trogonBoard } from '../src/index.ts';

const key = 'support';
const app = 'http://localhost:4110/api/board';
const engine: SelfCaller = { self: 'sync', origin: { via: { kind: 'engine' } } };
const client: SelfCaller = { self: null, origin: { via: { kind: 'client', name: null } } };
const author = { id: `${key}:user:U0123ABC`, handle: 'ada', name: 'Ada', avatar: null, isBot: false };

function deferred() {
  let resolve = () => {};
  const promise = new Promise<void>((complete) => {
    resolve = complete;
  });
  return { promise, resolve };
}

class Provider extends SyncProvider {
  constructor(sync: SyncFn) {
    super({ platform: 'slack' }, sync);
  }
  async receive(): Promise<never> {
    throw new Error('no provider webhook');
  }
  async resolveChannel(channel: string): Promise<string> {
    return channel;
  }
  async resolveTarget(): Promise<never> {
    throw new Error('no provider target lookup');
  }
  async post(): Promise<never> {
    throw new Error('no provider post');
  }
  event({ id, key, event, raw }: SyncContext) {
    return envelope(this.platform, key, event, raw, id);
  }
}

function item(id: string): InboxItem {
  return {
    id,
    key,
    thread: `${key}:C0123:${id}`,
    lease: `fixture-${id}`,
    attempt: 0,
    raw: null,
    event: {
      kind: 'message',
      channel: `${key}:C0123`,
      thread: `${key}:C0123:${id}`,
      subthread: null,
      message: id,
      isRoot: true,
      text: id,
      context: null,
      author,
    },
  };
}

function explicit(text: string): Protocol['syncImport']['input'] {
  return { op: 'post', channel: 'release', text, author, from: key, origin: null };
}

function fixture(items: InboxItem[], sync: SyncFn) {
  const imports: Array<{ text: string; id: string | null; lease: string | null }> = [];
  const other: Array<{ path: string; id: string | null; lease: string | null }> = [];
  let pulled = false;
  const mounted = trogonBoard({
    url: app,
    basePath: '/api/board',
    sync: { [key]: new Provider(sync) },
    authenticate: ({ credential }) =>
      credential === 'person-fixture' ? { id: 'vercel:user:fixture-writer', kind: 'person', handle: 'writer' } : null,
    gateway: {
      url: 'http://localhost:4111/compat/vercel',
      credentialFor: () => 'person-fixture',
      selfCredential: () => 'connector-fixture',
      trust: {
        grants: async () => [
          { id: 'writer', principals: [{ kind: 'user', userId: 'fixture-writer' }], can: { '*': 'all' } },
        ],
      },
      fetch: async (input, init) => {
        const request = new Request(input, init);
        const path = new URL(request.url).pathname;
        const proof = {
          id: request.headers.get('x-board-inbox-id'),
          lease: request.headers.get('x-board-inbox-lease'),
        };
        if (path.endsWith('/sync/imports')) {
          const { text } = z.object({ text: z.string() }).parse(await request.json());
          imports.push({ text, ...proof });
          if (text === 'detached' && proof.id !== null)
            return Response.json({ error: { code: 'forbidden', message: 'lease is settled' } }, { status: 403 });
          return Response.json({ message: `message-${text}` });
        }
        other.push({ path, ...proof });
        if (path.endsWith('/me')) {
          const principal =
            request.headers.get('authorization') === 'Bearer person-fixture' ? 'vercel:user:fixture-writer' : 'machine';
          return Response.json({ principal, actor: principal, profile: null });
        }
        if (path.endsWith('/watchers')) return Response.json({ owner: 'machine', ...(await request.json()) });
        if (path.endsWith(`/inbox/${key}/next`)) {
          const batch = pulled ? [] : items;
          pulled = true;
          return Response.json({ items: batch });
        }
        if (path.endsWith('/sync/find')) return Response.json({ thread: null, message: null });
        if (path.endsWith('/ack')) return Response.json({ ok: true });
        assert.equal(path, '/compat/vercel/watchers/matches');
        return Response.json({ matches: [] });
      },
    },
  });
  return { ...mounted, imports, other };
}

test('parallel stock intake callbacks carry only their own lease proof on engine imports', async () => {
  let started = 0;
  const ready = deferred();
  const another = fixture([], () => {});
  const mounted = fixture([item('first'), item('second')], async (sync) => {
    if (sync.direction !== 'in') return;
    if (++started === 2) ready.resolve();
    await ready.promise;
    if (sync.event.id === 'first') await setTimeout(5);
    await sync.import('release');
    if (sync.event.id === 'first') {
      await mounted.backend.syncImport(client, explicit('client'), new AbortController().signal);
      const response = await mounted.POST(
        new Request(`${app}/sync/imports`, {
          method: 'POST',
          headers: { authorization: 'Bearer person-fixture', 'content-type': 'application/json' },
          body: JSON.stringify(explicit('verified')),
        }),
      );
      assert.equal(response.status, 200);
      await another.backend.syncImport(engine, explicit('another-backend'), new AbortController().signal);
    }
  });
  assert.equal(await mounted.backend.runWatchers(), 2);
  await mounted.backend.syncImport(engine, explicit('outside'), new AbortController().signal);
  assert.deepEqual(
    mounted.imports.toSorted((a, b) => a.text.localeCompare(b.text)),
    [
      { text: 'client', id: null, lease: null },
      { text: 'first', id: 'first', lease: 'fixture-first' },
      { text: 'outside', id: null, lease: null },
      { text: 'second', id: 'second', lease: 'fixture-second' },
      { text: 'verified', id: null, lease: null },
    ],
  );
  assert.deepEqual(another.imports, [{ text: 'another-backend', id: null, lease: null }]);
  assert.ok(mounted.other.every(({ id, lease }) => id === null && lease === null));
});

test('detached intake continuations retain proof so the native settled lease can refuse them', async () => {
  const release = deferred();
  let detached: Promise<unknown> | undefined;
  const mounted = fixture([item('first')], async (sync) => {
    if (sync.direction !== 'in') return;
    await sync.import('release');
    detached = release.promise.then(() =>
      mounted.backend.syncImport(engine, explicit('detached'), new AbortController().signal),
    );
  });
  await mounted.backend.runWatchers();
  assert.ok(detached);
  release.resolve();
  await assert.rejects(detached, { status: 403, code: 'forbidden' });
  assert.deepEqual(mounted.imports.at(-1), { text: 'detached', id: 'first', lease: 'fixture-first' });
});

test('a canceled intake callback cannot send an engine import with its default SDK signal', async () => {
  const entered = deferred();
  const release = deferred();
  const controller = new AbortController();
  const stopped = new Error('fixture canceled');
  const mounted = fixture([item('first')], async (sync) => {
    if (sync.direction !== 'in') return;
    entered.resolve();
    await release.promise;
    await sync.import('release');
  });
  const running = mounted.backend.runWatchers(controller.signal);
  await entered.promise;
  controller.abort(stopped);
  release.resolve();
  await assert.rejects(running, (error) => error === stopped);
  assert.deepEqual(mounted.imports, []);
  assert.equal(mounted.other.filter(({ path }) => path.endsWith('/ack')).length, 0);
});
