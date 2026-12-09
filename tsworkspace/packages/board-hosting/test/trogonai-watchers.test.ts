import assert from 'node:assert/strict';
import { test } from 'node:test';

import { type BoardBinding, type BoardEventView, HttpError, type InboxItem } from '@vercel/board';
import { z } from 'zod';

import { createTrogonAiWatchers } from '../src/trogonai-watchers.ts';

const owner = 'vercel:user:watcher-fixture';
const watch = { release: { tail: 'release --text "ready to ship"' } };
const registration = z.object({ watch: z.record(z.string(), z.object({ tail: z.string() })) });
const ack = z.object({ lease: z.string(), error: z.string().optional(), skip: z.boolean().optional() });

function binding(
  run: BoardBinding['run'],
  subscriptions: BoardBinding['subscriptions'] = { release: { kind: 'tail', tail: watch.release.tail } },
): BoardBinding {
  const unused = (): never => {
    throw new Error('unexpected Board hook');
  };
  return {
    name: null,
    team: null,
    ensure: false,
    subscriptions,
    sync: [],
    logins: false,
    run,
    receive: unused,
    pull: unused,
    readSource: unused,
    joinSource: unused,
    locate: unused,
    linkOf: unused,
    typing: unused,
    accessNow: unused,
    explain: unused,
    project: unused,
    handle: unused,
    url: unused,
  };
}

function delivery(
  id: string,
  options: { watcher?: string; attempt?: number; actor?: string; scheduled?: boolean } = {},
) {
  return {
    id,
    watcher: options.watcher ?? 'release',
    thread: `fixture-thread-${id}`,
    lease: `fixture-${id}-${options.attempt ?? 0}`,
    attempt: options.attempt ?? 0,
    event: {
      type: 'message.posted',
      cursor: id,
      createdAt: '2026-11-01T00:00:00Z',
      payload: {},
      ...(options.actor ? { actor: { id: options.actor } } : {}),
      ...(options.scheduled ? { message: { schedule: { id: 'fixture-schedule', n: 1 } } } : {}),
    },
  };
}

test('the bound watcher runs leased events and gives retries a stable trigger', async () => {
  const acknowledgments: Array<{ path: string; body: z.infer<typeof ack> }> = [];
  const triggered: Array<{ id: string; cursor: string; trigger: string; attempt: number }> = [];
  let pass = 0;
  let registered = 0;
  const runner = createTrogonAiWatchers(async () => {
    pass += 1;
    return async (path, init) => {
      if (path === '/me') return Response.json({ principal: owner, actor: owner, profile: null });
      if (path === '/watchers') {
        assert.equal(init.method, 'POST');
        assert.deepEqual(registration.parse(JSON.parse(String(init.body))).watch, watch);
        registered += 1;
        return Response.json({ owner, watch });
      }
      if (path === '/watchers/matches?limit=10') {
        return Response.json({
          matches:
            pass === 1
              ? [
                  delivery('retry'),
                  delivery('own', { actor: `${owner}+release` }),
                  delivery('scheduled', { actor: `${owner}+release`, scheduled: true }),
                  delivery('stale', { watcher: 'previous' }),
                ]
              : [delivery('retry', { attempt: 1 })],
        });
      }
      acknowledgments.push({ path, body: ack.parse(JSON.parse(String(init.body))) });
      if (path === '/watchers/matches/stale/ack') {
        throw new HttpError(409, 'stale_lease', 'fixture retired lease');
      }
      return Response.json({ ok: true });
    };
  });
  runner.bind(
    binding(async (id, event: BoardEventView, metadata) => {
      triggered.push({ id, cursor: event.cursor, ...metadata });
      if (event.cursor === 'retry' && metadata.attempt === 1) throw new Error('failed to send a secret-shaped detail');
    }),
  );
  assert.equal(pass, 0);

  assert.deepEqual(await Promise.all([runner.run(), runner.run()]), [4, 4]);
  assert.equal(await runner.run(), 1);
  assert.equal(runner.principal(), owner);
  assert.equal(registered, 2);
  assert.deepEqual(triggered, [
    { id: 'release', cursor: 'retry', trigger: 'watch:release:retry', attempt: 1 },
    { id: 'release', cursor: 'scheduled', trigger: 'watch:release:scheduled', attempt: 1 },
    { id: 'release', cursor: 'retry', trigger: 'watch:release:retry', attempt: 2 },
  ]);
  const forMatch = (name: string) =>
    acknowledgments.filter(({ path }) => path === `/watchers/matches/${name}/ack`).map(({ body }) => body);
  assert.deepEqual(forMatch('retry'), [
    { lease: 'fixture-retry-0', error: 'watcher callback failed' },
    { lease: 'fixture-retry-1' },
  ]);
  assert.deepEqual(forMatch('own'), [{ lease: 'fixture-own-0', skip: true }]);
  assert.deepEqual(forMatch('scheduled'), [{ lease: 'fixture-scheduled-0' }]);
  assert.deepEqual(forMatch('stale'), [{ lease: 'fixture-stale-0', skip: true }]);
});

test('an unbound watcher cannot start using the connector credential', async () => {
  const runner = createTrogonAiWatchers(async () => {
    throw new Error('unexpected transport');
  });
  await assert.rejects(runner.run(), /not bound/);
});

test('registered connectors receive inbox leases and run outbound sync with fenced acknowledgments', async () => {
  const key = 'support';
  const sync = [{ key, platform: 'slack' }];
  const received: Array<{ key: string; id: string; attempt: number; raw: unknown; signal: AbortSignal }> = [];
  const triggered: Array<{ id: string; trigger: string; attempt: number }> = [];
  const acknowledgments: Array<{ path: string; body: z.infer<typeof ack> }> = [];
  const item = (id: string, attempt = 0): InboxItem => ({
    id,
    key,
    thread: `${key}:C0123:${id}`,
    lease: `fixture-${id}-${attempt}`,
    attempt,
    event: {
      kind: 'deleted',
      channel: `${key}:C0123`,
      thread: `${key}:C0123:${id}`,
      subthread: null,
      message: '1730000000.000002',
    },
    raw: { event: id },
  });
  let pass = 0;
  const runner = createTrogonAiWatchers(async () => {
    pass += 1;
    return async (path, init) => {
      if (path === '/me') return Response.json({ principal: owner, actor: owner, profile: null });
      if (path === '/watchers') {
        assert.deepEqual(JSON.parse(String(init.body)), { watch: {}, sync });
        return Response.json({ owner, watch: {}, sync });
      }
      if (path === '/watchers/matches?limit=10') {
        return Response.json({ matches: pass === 1 ? [delivery('outbound', { watcher: '@sync' })] : [] });
      }
      if (path === `/inbox/${key}/next?limit=10`) {
        return Response.json({
          items: pass === 1 ? [item('retry'), item('stale'), item('normal')] : [item('retry', 1)],
        });
      }
      acknowledgments.push({ path, body: ack.parse(JSON.parse(String(init.body))) });
      if (path === `/inbox/${key}/stale/ack`) {
        return Response.json({ error: { code: 'stale_lease' } }, { status: 409 });
      }
      return Response.json({ ok: true });
    };
  });
  const hooks = binding(
    async (id, _event, metadata) => {
      triggered.push({ id, ...metadata });
    },
    { '@sync': { kind: 'sync' } },
  );
  hooks.sync = sync;
  hooks.receive = async (key, incoming, metadata) => {
    assert.deepEqual(incoming.event, item(metadata.id).event);
    received.push({ key, id: metadata.id, attempt: metadata.attempt, raw: incoming.raw, signal: metadata.signal });
    if (metadata.id === 'retry' && metadata.attempt === 1) throw new Error('provider-private detail');
  };
  runner.bind(hooks);
  const signal = new AbortController().signal;

  assert.deepEqual(await Promise.all([runner.run(signal), runner.run(signal)]), [4, 4]);
  assert.equal(await runner.run(signal), 1);
  assert.deepEqual(triggered, [{ id: '@sync', trigger: 'watch:@sync:outbound', attempt: 1 }]);
  assert.deepEqual(received, [
    { key, id: 'retry', attempt: 1, raw: { event: 'retry' }, signal },
    { key, id: 'stale', attempt: 1, raw: { event: 'stale' }, signal },
    { key, id: 'normal', attempt: 1, raw: { event: 'normal' }, signal },
    { key, id: 'retry', attempt: 2, raw: { event: 'retry' }, signal },
  ]);
  const acknowledged = (id: string) =>
    acknowledgments.filter(({ path }) => path === `/inbox/${key}/${id}/ack`).map(({ body }) => body);
  assert.deepEqual(acknowledged('retry'), [
    { lease: 'fixture-retry-0', error: 'connector callback failed' },
    { lease: 'fixture-retry-1' },
  ]);
  assert.deepEqual(acknowledged('normal'), [{ lease: 'fixture-normal-0' }]);
});

test('inbox batches preserve connector ownership and one event per external thread', async () => {
  const key = 'support';
  const sync = [{ key, platform: 'slack' }];
  const original: InboxItem = {
    id: 'one',
    key,
    thread: `${key}:C0123:thread`,
    lease: 'fixture-one',
    attempt: 0,
    event: {
      kind: 'deleted',
      channel: `${key}:C0123`,
      thread: `${key}:C0123:thread`,
      subthread: null,
      message: '1730000000.000002',
    },
    raw: null,
  };
  const batches = [
    [{ ...original, key: 'another' }],
    [{ ...original, thread: `${key}:C0123:other` }],
    [{ ...original, event: { ...original.event, channel: 'another:C0123' } }],
    [{ ...original, event: { ...original.event, subthread: 'another:C0123:child' } }],
    [original, { ...original, id: 'two', lease: 'fixture-two' }],
    [original, { ...original, thread: `${key}:C0123:other` }],
  ];
  for (const items of batches) {
    let received = 0;
    let acknowledged = 0;
    const runner = createTrogonAiWatchers(async () => async (path) => {
      if (path === '/me') return Response.json({ principal: owner, actor: owner, profile: null });
      if (path === '/watchers') return Response.json({ owner, watch: {}, sync });
      if (path === `/inbox/${key}/next?limit=10`) return Response.json({ items });
      if (path.endsWith('/ack')) acknowledged += 1;
      return Response.json({ matches: [] });
    });
    const hooks = binding(async () => {}, {});
    hooks.sync = sync;
    hooks.receive = async () => {
      received += 1;
    };
    runner.bind(hooks);

    await assert.rejects(runner.run(), { status: 502, code: 'invalid_watcher_response' });
    assert.equal(received, 0);
    assert.equal(acknowledged, 0);
  }
});

test('an aborted connector callback leaves its inbox lease unacknowledged', async () => {
  const key = 'support';
  const sync = [{ key, platform: 'slack' }];
  const controller = new AbortController();
  const stopped = new Error('fixture stopped');
  let acknowledgments = 0;
  const runner = createTrogonAiWatchers(async () => async (path) => {
    if (path === '/me') return Response.json({ principal: owner, actor: owner, profile: null });
    if (path === '/watchers') return Response.json({ owner, watch: {}, sync });
    if (path === `/inbox/${key}/next?limit=10`)
      return Response.json({
        items: [
          {
            id: 'one',
            key,
            thread: `${key}:C0123:thread`,
            lease: 'fixture-one',
            attempt: 0,
            event: {
              kind: 'deleted',
              channel: `${key}:C0123`,
              thread: `${key}:C0123:thread`,
              subthread: null,
              message: '1730000000.000002',
            },
            raw: null,
          },
        ],
      });
    acknowledgments += 1;
    return Response.json({ ok: true });
  });
  const hooks = binding(async () => {}, {});
  hooks.sync = sync;
  hooks.receive = async (_key, _incoming, { signal }) => {
    assert.equal(signal, controller.signal);
    controller.abort(stopped);
    throw stopped;
  };
  runner.bind(hooks);

  await assert.rejects(runner.run(controller.signal), (error) => error === stopped);
  assert.equal(acknowledgments, 0);
});

test('a changed native identity cannot replace another owner’s watcher registration', async () => {
  let registrations = 0;
  let actor = owner;
  const runner = createTrogonAiWatchers(async () => async (path) => {
    if (path === '/me') return Response.json({ principal: actor, actor, profile: null });
    if (path === '/watchers') {
      registrations += 1;
      return Response.json({ owner: actor, watch });
    }
    return Response.json({ matches: [] });
  });
  runner.bind(binding(async () => {}));
  assert.equal(await runner.run(), 0);
  actor = 'vercel:user:another-fixture';
  await assert.rejects(runner.run(), /watcher principal changed/);
  assert.equal(registrations, 1);
});
