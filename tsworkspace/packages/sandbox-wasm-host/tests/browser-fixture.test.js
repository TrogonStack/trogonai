import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { mkdir, mkdtemp, rm, stat, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';

import { BrowserMachine } from '../src/index.js';
import { browserCatalog, firstPartyColdConfig, isHostModule } from './browser-fixture.js';
import { proveFirstPartyCold } from './browser-session.js';

test('cold catalog serves the explicit core and pinned guest files without a warm snapshot', async (t) => {
  const root = await mkdtemp(join(tmpdir(), 'darwin-cold-fixture-'));
  t.after(() => rm(root, { recursive: true, force: true }));
  const fixture = join(root, 'guest');
  await mkdir(join(fixture, 'chunks'), { recursive: true });
  const bytes = Buffer.from([0, 97, 115, 109, 1, 0, 0, 0]);
  const core = join(root, 'compiled.wasm');
  await writeFile(core, bytes);
  await writeFile(join(fixture, 'kernel'), 'test kernel');
  await writeFile(join(fixture, 'initrd.cpio.gz'), 'test initrd');
  await writeFile(
    join(fixture, 'disk.json'),
    JSON.stringify({ totalBytes: 64, chunkSize: 32, compression: 0, presentChunks: [1] }),
  );
  await writeFile(join(fixture, 'chunks', '1.bin'), Buffer.alloc(32, 97));

  const { catalog, files } = await browserCatalog(fixture, core);
  assert.equal(files.get(catalog.module.url), core);
  assert.equal(catalog.module.sha256, createHash('sha256').update(bytes).digest('hex'));
  assert.equal(catalog.module.byteLength, bytes.length);
  assert.equal(catalog.disk.chunks[0][0], 1);
  assert.equal(catalog.disk.chunks[0][1].sha256, createHash('sha256').update(Buffer.alloc(32, 97)).digest('hex'));
  assert.ok(!('snapshot' in catalog));
  assert.ok(!files.has('/assets/runtime.wasm'));
  assert.ok(!files.has('/assets/snapshot.kwsn'));

  await writeFile(join(fixture, 'snapshot.kwsn'), 'warm snapshot');
  await writeFile(join(fixture, 'runtime.wasm'), 'fixture runtime');
  const legacy = await browserCatalog(fixture);
  assert.equal(legacy.catalog.snapshot.url, '/assets/snapshot.kwsn');
  assert.equal(legacy.files.get(legacy.catalog.module.url), join(fixture, 'runtime.wasm'));
});

test('explicit cold mode rejects a missing exchange before browser startup', async () => {
  assert.equal(await firstPartyColdConfig({}), undefined);
  await assert.rejects(firstPartyColdConfig({ SANDBOX_FIRST_PARTY_COLD: '1' }), /SANDBOX_DARWIN_CHECKPOINT_TEST/);
  await assert.rejects(
    firstPartyColdConfig({
      SANDBOX_FIRST_PARTY_COLD: '1',
      SANDBOX_DARWIN_CHECKPOINT_TEST: '/absent-test-fixture/exchange',
    }),
    /SANDBOX_DARWIN_CHECKPOINT_TEST/,
  );
});

test('cold proof exchanges distinct guest bytes and reads both living copies', async (t) => {
  const fixture = { kernel: {}, initrd: {} };
  const assets = { module: { sha256: 'synthetic-core' }, disk: {} };
  const checksum = '4134529375 20 /tmp/first-party-browser-state';
  const stages = [],
    boots = [],
    closed = [],
    commands = [];
  t.mock.method(globalThis, 'fetch', async (url, request) => {
    if (url === '/stage') stages.push(request.body);
    else {
      assert.equal(url, '/exchange');
      assert.equal(await request.body.text(), 'browser checkpoint');
      return new Response('managed checkpoint');
    }
    return new Response();
  });
  t.mock.method(BrowserMachine, 'open', async (selected, boot, options) => {
    assert.equal(selected, assets);
    assert.equal(options.network, undefined);
    assert.equal(options.metal, undefined);
    boots.push(boot.kind);
    if (boot.kind === 'cold') {
      assert.equal(boot.kernel, fixture.kernel);
      assert.equal(boot.initrd, fixture.initrd);
    } else {
      assert.equal(await boot.state.text(), boots.length === 5 ? 'managed checkpoint' : 'browser checkpoint');
    }
    return {
      closed: new Promise(() => {}),
      write(input) {
        const text = input.trim();
        let output;
        if (text === 'uname -s -m') output = 'Darwin arm64';
        else if (text.includes('/usr/bin/clone-probe'))
          output =
            'clone-probe ' + Math.floor(Date.now() / 1000) + ' ' + boots.length + ' ' + String(boots.length).repeat(32);
        else if (
          text ===
          "printf 'first-party-browser\\n' >/tmp/first-party-browser-state && sync && cksum /tmp/first-party-browser-state"
        )
          output = checksum;
        else if (
          text ===
            'while IFS= read -r line || [ -n "$line" ]; do printf \'%s\\n\' "$line"; done </tmp/first-party-browser-state' &&
          boot.kind === 'checkpoint'
        )
          output = 'managed-update';
        else if (text.includes('ram- "$trg_ram"') && boot.kind === 'cold') output = 'ram-parent';
        else if (text === 'cksum /tmp/first-party-browser-state' && boot.kind === 'cold') output = checksum;
        else assert.fail('Unexpected guest command ' + text);
        commands.push([boot.kind, text]);
        options.onConsole(new TextEncoder().encode('\n' + output + '\n'));
      },
      checkpoint: async () => new Blob(['browser checkpoint']),
      fork: async (options) =>
        BrowserMachine.open(assets, { kind: 'checkpoint', state: new Blob(['browser checkpoint']) }, options),
      close: () => closed.push(boot.kind),
    };
  });
  const result = await proveFirstPartyCold(assets, fixture);
  assert.deepEqual(result, {
    boot: 'cold',
    ramClones: 3,
    guest: 'Darwin arm64',
    moduleSha256: 'synthetic-core',
    original: checksum,
    portableFile: 'managed-update',
  });
  assert.deepEqual(boots, ['cold', ...Array(4).fill('checkpoint')]);
  assert.deepEqual(closed, [...Array(4).fill('checkpoint'), 'cold']);
  assert.deepEqual(stages, ['first-party cold boot', 'RAM clones', 'portable checkpoint']);
  assert.deepEqual(
    commands.slice(-2).map(([kind]) => kind),
    ['checkpoint', 'cold'],
  );
});

test('a cold guest halt returns the core diagnostics during UART polling', { timeout: 3000 }, async (t) => {
  t.mock.method(globalThis, 'fetch', async () => new Response());
  const halt = Promise.withResolvers();
  let closed = false;
  t.mock.method(BrowserMachine, 'open', async () => ({
    closed: halt.promise,
    write() {
      halt.resolve({ kind: 'halted', reason: 2, programCounter: 0x1000n, instructions: 14n, instruction: 0xdeadbeef });
    },
    close() {
      closed = true;
    },
  }));
  await assert.rejects(
    proveFirstPartyCold({ module: {} }, {}),
    /reason 2, PC 0x1000, 14 instructions, opcode 0xdeadbeef/,
  );
  assert.equal(closed, true);
});

test('a cold worker error reaches the caller during UART polling', { timeout: 3000 }, async (t) => {
  t.mock.method(globalThis, 'fetch', async () => new Response());
  const error = new Error('fixture worker error');
  t.mock.method(BrowserMachine, 'open', async () => ({
    closed: Promise.resolve({ kind: 'error', error }),
    write() {},
    close() {},
  }));
  await assert.rejects(proveFirstPartyCold({ module: {} }, {}), error);
});

test('the cold CLI refuses an absent exchange before spawning the browser', async (t) => {
  const root = await mkdtemp(join(tmpdir(), 'darwin-cold-startup-'));
  t.after(() => rm(root, { recursive: true, force: true }));
  const browser = join(root, 'browser'),
    marker = join(root, 'started');
  await writeFile(browser, '#!/bin/sh\ntouch "$MARKER"\n', { mode: 0o700 });
  const output = spawnSync(
    process.execPath,
    ['--test', fileURLToPath(new URL('./chromium.test.js', import.meta.url))],
    {
      env: {
        ...process.env,
        NODE_TEST_CONTEXT: undefined,
        SANDBOX_DARWIN_CHECKPOINT_TEST: undefined,
        MARKER: marker,
        SANDBOX_CHROME: browser,
        SANDBOX_FIRST_PARTY_COLD: '1',
        SANDBOX_WASM_FIXTURES: root,
      },
      encoding: 'utf8',
      timeout: 10000,
    },
  );
  assert.equal(output.status, 1);
  assert.match(output.stdout + output.stderr, /SANDBOX_DARWIN_CHECKPOINT_TEST/);
  await assert.rejects(stat(marker), { code: 'ENOENT' });
});

test('browser servers serve the boot entropy module and restrict requests to host modules', () => {
  assert.equal(isHostModule('/src/boot-entropy.js'), true);
  assert.equal(isHostModule('/src/worker.js'), true);
  for (const path of ['/src/../test.js', '/src/nested/module.js', '/src/index.d.ts', '/src/worker.js?x']) {
    assert.equal(isHostModule(path), false);
  }
});
