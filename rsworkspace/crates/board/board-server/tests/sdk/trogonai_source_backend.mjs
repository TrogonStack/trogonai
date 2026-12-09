import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { createRequire } from 'node:module';
import { join } from 'node:path';
import { setTimeout } from 'node:timers/promises';
import { pathToFileURL } from 'node:url';

const [hostingDirectory, packageDirectory, phase] = process.argv.slice(1);
const resolve = createRequire(join(hostingDirectory, 'package.json')).resolve;
const { z } = await import(pathToFileURL(resolve('zod')));
const settings = z.object({
  url: z.string().url(), token: z.string().min(1), channel: z.string().min(1), key: z.string().min(1),
  replyThread: z.string().min(1), phase: z.enum(['retry', 'complete']),
  events: z.array(z.object({ id: z.string().min(1), thread: z.string().min(1) })).length(2),
  expected: z.array(z.object({ thread: z.string(), root: z.string(), message: z.string() })),
}).parse({
  url: process.env.BOARD_ADAPTER_TEST_URL, token: process.env.BOARD_ADAPTER_TEST_TOKEN,
  channel: process.env.BOARD_ADAPTER_TEST_CHANNEL, key: process.env.BOARD_ADAPTER_TEST_KEY,
  replyThread: process.env.BOARD_ADAPTER_TEST_REPLY_THREAD, phase,
  events: JSON.parse(process.env.BOARD_ADAPTER_TEST_EVENTS), expected: JSON.parse(process.env.BOARD_ADAPTER_TEST_EXPECTED),
});
const stock = createRequire(join(packageDirectory, 'package.json')).resolve;
assert.equal(JSON.parse(await readFile(join(packageDirectory, 'package.json'), 'utf8')).version, '0.57.0');
const { envelope, SyncProvider } = await import(pathToFileURL(stock('@vercel/board/sync')));
const { trogonBoard } = await import(pathToFileURL(createRequire(join(hostingDirectory, 'package.json')).resolve('@trogonai/board-hosting')));
let fetched = 0;
class Provider extends SyncProvider {
  constructor(sync) { super({ platform: 'slack' }, sync); }
  async receive() { throw new Error('no provider webhook'); }
  async resolveChannel(channel) { return channel; }
  async resolveTarget() { throw new Error('no provider target lookup'); }
  async post() { throw new Error('no provider delivery'); }
  async fetchRoot(thread) {
    if (`${settings.key}:${thread}` !== settings.replyThread) return null;
    fetched += 1;
    return { text: 'Fetched root before reply', labels: {}, raw: null,
      author: { id: `${settings.key}:user:UFETCH`, handle: 'fetch', name: 'Fetched author', avatar: null, isBot: false } };
  }
  event({ id, key, event, raw }) { return envelope(this.platform, key, event, raw, id); }
}
const completed = new Map();
const proofs = [];
const failures = [];
let release;
const later = new Promise((resolve) => { release = resolve; });
let detached;
const { backend, team } = trogonBoard({
  url: 'http://board-source.fixture.invalid/api/board', basePath: '/api/board',
  gateway: {
    url: settings.url, credentialFor: () => null, selfCredential: () => settings.token, trust: { grants: async () => [] },
    async fetch(input, init) {
      const request = new Request(input, init);
      const isImport = new URL(request.url).pathname.endsWith('/sync/imports');
      const body = isImport ? await request.clone().json() : null;
      if (isImport)
        proofs.push({ id: request.headers.get('x-board-inbox-id'), lease: request.headers.get('x-board-inbox-lease') });
      const response = await fetch(request);
      if (!response.ok) {
        const error = await response.clone().json().catch(() => null);
        failures.push({ frame: body?.origin?.message?.startsWith('root:') ? 'fetched-root' : body?.re ? 'reply' : isImport ? 'root' : 'lookup',
          status: response.status, code: error?.error?.code });
      }
      return response;
    },
  },
  sync: { [settings.key]: new Provider(async (sync) => {
    if (sync.direction !== 'in') return;
    const expectedEvent = settings.events.find(({ thread }) => thread === sync.event.thread);
    assert.ok(expectedEvent);
    assert.equal(sync.event.id, expectedEvent.id);
    const imported = await sync.import(settings.channel);
    assert.ok(imported.root && imported.message);
    const expected = settings.expected.find(({ thread }) => thread === sync.event.thread);
    if (expected) assert.deepEqual(imported, { root: expected.root, message: expected.message });
    completed.set(sync.event.thread, imported);
    if (settings.phase === 'retry') throw new Error('retry after committed native imports');
    if (sync.event.isRoot) {
      detached = later.then(() => backend.syncImport({ self: 'sync', origin: { via: { kind: 'engine' } } }, {
        op: 'post', channel: settings.channel, from: settings.key, author: sync.event.author, text: 'must not import after acknowledgment',
        id: `late-${sync.event.id}`, source: { key: settings.key, channel: sync.event.channel, thread: sync.event.thread },
        origin: { channel: sync.event.channel, thread: sync.event.thread, subthread: null, message: sync.event.message, context: null },
      }, new AbortController().signal));
    }
  }) },
});
for (let attempt = 0; attempt < 100 && completed.size < settings.events.length; attempt++) {
  await backend.runWatchers();
  if (completed.size < settings.events.length) await setTimeout(50);
}
assert.equal(completed.size, settings.events.length, `all native imports must finish before retry or acknowledgment: ${JSON.stringify(failures)}`);
assert.equal(fetched, settings.phase === 'retry' ? 1 : 0);
if (settings.phase === 'retry') {
  assert.equal(proofs.length, 3, 'the root and first-seen reply must commit on their initial leases');
  const reply = settings.events.find(({ thread }) => thread === settings.replyThread);
  const pair = proofs.filter(({ id }) => id === reply.id);
  assert.equal(pair.length, 2, 'the fetched root and reply must use their queued event proof');
  assert.ok(pair[0].lease && pair[0].lease === pair[1].lease, 'both imports must keep the same live lease');
  assert.ok(proofs.every(({ id, lease }) => settings.events.some((event) => event.id === id) && lease));
}
if (settings.phase === 'complete') {
  assert.deepEqual(await team.inboxNext(settings.key), []);
  assert.ok(detached);
  release();
  await assert.rejects(detached, { status: 403, code: 'forbidden' });
}
