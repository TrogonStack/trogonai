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
  url: z.string().url(),
  token: z.string().min(1),
  channel: z.string().min(1),
  key: z.string().min(1),
  inbox: z.string().min(1),
  message: z.string(),
  phase: z.enum(['retry', 'complete', 'revoked']),
}).parse({
  url: process.env.BOARD_ADAPTER_TEST_URL,
  token: process.env.BOARD_ADAPTER_TEST_TOKEN,
  channel: process.env.BOARD_ADAPTER_TEST_CHANNEL,
  key: process.env.BOARD_ADAPTER_TEST_KEY,
  inbox: process.env.BOARD_ADAPTER_TEST_INBOX_ID,
  message: process.env.BOARD_ADAPTER_TEST_MESSAGE_ID,
  phase,
});
const packageJson = JSON.parse(await readFile(join(packageDirectory, 'package.json'), 'utf8'));
assert.equal(packageJson.version, '0.57.0');
const stock = createRequire(join(packageDirectory, 'package.json')).resolve;
const { envelope, SyncProvider } = await import(pathToFileURL(stock('@vercel/board/sync')));
const { trogonBoard } = await import(pathToFileURL(createRequire(join(hostingDirectory, 'package.json')).resolve('@trogonai/board-hosting')));

class Provider extends SyncProvider {
  constructor(sync) { super({ platform: 'slack' }, sync); }
  async receive() { throw new Error('no live provider webhook'); }
  async resolveChannel(channel) { return channel; }
  async resolveTarget() { throw new Error('no provider target resolution'); }
  async post() { throw new Error('no provider delivery'); }
  event({ id, key, event, raw }) { return envelope(this.platform, key, event, raw, id); }
}

let callbacks = 0;
let result;
const appURL = 'http://board-sync.fixture.invalid/api/board';
const { team, backend } = trogonBoard({
  url: appURL,
  basePath: '/api/board',
  gateway: {
    url: settings.url,
    credentialFor: () => null,
    selfCredential: () => settings.token,
    trust: { grants: async () => [] },
  },
  sync: {
    [settings.key]: new Provider(async (sync) => {
      if (sync.direction !== 'in') return;
      callbacks += 1;
      assert.equal(sync.event.id, settings.inbox);
      assert.deepEqual(sync.event.raw, { marker: 'hosted-inbox' });
      const imported = await sync.import(settings.channel);
      assert.ok(imported.root && imported.message);
      if (settings.message) assert.equal(imported.message, settings.message);
      result = imported;
      if (settings.phase === 'retry') throw new Error('retry after the native write committed');
    }),
  },
});

const discovery = z.object({
  url: z.string().url(),
  audience: z.string(),
  sync: z.array(z.object({ key: z.string(), platform: z.string() })),
});
const publicDiscovery = await team.fetch(new Request(appURL + '/'));
assert.equal(publicDiscovery.status, 200);
for (const body of [await team.discovery(), await publicDiscovery.json()]) {
  const found = discovery.parse(body);
  assert.equal(found.url, appURL);
  assert.equal(found.audience, appURL);
  assert.deepEqual(found.sync, [{ key: settings.key, platform: 'slack' }]);
}

if (settings.phase === 'revoked') {
  await assert.rejects(backend.runWatchers(), { status: 403, code: 'forbidden' });
  await assert.rejects(team.inboxNext(settings.key), { status: 403, code: 'forbidden' });
  assert.equal(callbacks, 0);
} else {
  for (let attempt = 0; attempt < 60 && callbacks === 0; attempt++) {
    await backend.runWatchers();
    if (callbacks === 0) await setTimeout(50);
  }
  assert.equal(callbacks, 1);
  assert.ok(result?.message, 'the native import must finish before acknowledgment');
  if (settings.phase === 'complete') {
    assert.deepEqual(await team.inboxNext(settings.key), []);
    await backend.runWatchers();
    assert.equal(callbacks, 1);
  }
}
