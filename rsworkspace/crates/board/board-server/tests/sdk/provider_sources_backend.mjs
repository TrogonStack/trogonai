import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { join } from 'node:path';
import { pathToFileURL } from 'node:url';

const [hosting, packageDirectory] = process.argv.slice(1);
const resolve = createRequire(join(hosting, 'package.json')).resolve;
const { z } = await import(pathToFileURL(resolve('zod')));
const configuration = z.object({
  BOARD_PROVIDER_TEST_URL: z.string().url(),
  BOARD_PROVIDER_TEST_MUTATE: z.string().url(),
}).parse(process.env);
const credentials = z.object({
  BOARD_PROVIDER_TEST_MANAGER: z.string().min(1),
  BOARD_PROVIDER_TEST_CONNECTOR: z.string().min(1),
}).safeParse(process.env);
if (!credentials.success) throw new Error('The provider fixture credentials are required');
assert.equal(createRequire(join(packageDirectory, 'package.json'))('@vercel/board/package.json').version, '0.57.0');
const stock = createRequire(join(packageDirectory, 'package.json')).resolve;
const { SyncProvider, envelope } = await import(pathToFileURL(stock('@vercel/board/sync')));
const { trogonBoard } = await import(pathToFileURL(join(hosting, 'src/index.ts')));

const key = 'provider-source';
const app = 'http://provider-board.fixture.invalid/api/board';
const permalink = 'https://chat.example.test/archives/C0123ABC/p1730000000000001';

class Provider extends SyncProvider {
  reads = [];
  joins = [];
  constructor() { super({ platform: 'slack' }, async () => undefined); }
  async receive() { throw new Error('No provider webhook in this fixture'); }
  async resolveChannel(channel) { return channel; }
  async resolveTarget() { throw new Error('No provider target resolution in this fixture'); }
  async post() { throw new Error('No provider delivery in this fixture'); }
  event({ id, key, event, raw }) { return envelope(this.platform, key, event, raw, id); }
  locate(url) {
    return url === permalink ? { thread: 'C0123ABC:1730000000.000001', message: '1730000000.000001' } : null;
  }
  async read(target, { limit, after }) {
    this.reads.push({ target, limit, after });
    return { channel: 'C0123ABC', name: 'support', thread: null, messages: [], more: false, next: null };
  }
  async join(target) {
    this.joins.push(target);
    return { channel: 'C0123ABC', name: 'support', joined: true };
  }
}

const provider = new Provider();
let delegated = false;
const mounted = trogonBoard({
  url: app,
  basePath: '/api/board',
  authenticate: () => ({ id: 'vercel:user:provider-manager', kind: 'person', handle: 'manager' }),
  sync: { [key]: provider },
  gateway: {
    url: configuration.BOARD_PROVIDER_TEST_URL,
    credentialFor: () => credentials.data.BOARD_PROVIDER_TEST_MANAGER + (delegated ? '.delegated' : ''),
    selfCredential: () => credentials.data.BOARD_PROVIDER_TEST_CONNECTOR,
    trust: { grants: async () => [{ id: 'people', principals: [{ kind: 'all-users' }], can: { '*': ['manage'] } }] },
  },
});

const read = (target) => mounted.GET(new Request(`${app}/sources/${key}/read?target=${encodeURIComponent(target)}&limit=7`));
assert.equal((await read('C0123ABC')).status, 200);
assert.deepEqual(provider.reads, [{ target: 'C0123ABC', limit: 7, after: null }]);
assert.equal((await mounted.POST(new Request(`${app}/sources/${key}/join`, {
  method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ target: '#support' }),
}))).status, 200);
assert.deepEqual(provider.joins, ['#support']);
assert.equal((await read(permalink)).status, 200);
assert.equal(provider.reads.at(-1).target, permalink);
assert.equal((await read('COTHER')).status, 403);
assert.equal(provider.reads.length, 2);

delegated = true;
assert.equal((await read('C0123ABC')).status, 403);
assert.equal(provider.reads.length, 2);
delegated = false;
const revoked = await fetch(configuration.BOARD_PROVIDER_TEST_MUTATE, {
  method: 'POST',
  headers: { authorization: `Bearer ${credentials.data.BOARD_PROVIDER_TEST_MANAGER}`, 'content-type': 'application/json' },
  body: JSON.stringify({ setConnectorSync: { channel: 'support/provider', workloadId: 'machine', key, enabled: false } }),
});
assert.equal(revoked.status, 200);
assert.equal((await read('C0123ABC')).status, 403);
assert.equal(provider.reads.length, 2);
