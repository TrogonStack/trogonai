import assert from 'node:assert/strict';
import { once } from 'node:events';
import { mkdtemp, readFile, rm } from 'node:fs/promises';
import { createServer } from 'node:http';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';

import { browserCatalog, firstPartyColdConfig, isHostModule } from './browser-fixture.js';
import { exchangeCheckpoint } from './checkpoint-exchange.js';
import { OwnedBrowserProcess } from './owned-browser-process.js';

const fixtures = process.env.SANDBOX_WASM_FIXTURES,
  chrome = process.env.SANDBOX_CHROME;
const cold = await firstPartyColdConfig(process.env);

for (const [engine, binary] of [
  ['Chromium', chrome],
  ['Firefox', process.env.SANDBOX_FIREFOX],
]) {
  test(
    engine +
      (cold
        ? ' cold boots the configured ARM64 core and exchanges Darwin storage'
        : ' verifies Darwin guest storage, networking and device availability'),
    {
      skip: !(binary && fixtures) && 'requires the browser executable and SANDBOX_WASM_FIXTURES',
      timeout: 600000,
    },
    async (t) => {
      const completion = Promise.withResolvers();
      let lastStage = 'browser startup';
      const { catalog: assets, files } = await browserCatalog(fixtures, cold?.core);
      const exchange = cold?.exchange ?? process.env.SANDBOX_DARWIN_CHECKPOINT_TEST;
      const server = createServer(async (req, res) => {
        let mime = 'application/octet-stream',
          body;
        try {
          if (req.url === '/') {
            lastStage = 'loading page module';
            mime = 'text/html';
            body = '<script type="module" src="/tests/browser-session.js"></script>';
          } else if (req.url === '/fixture') {
            lastStage = 'asset discovery';
            mime = 'application/json';
            body = JSON.stringify({
              ...assets,
              exchange: Boolean(exchange),
              firstPartyCold: Boolean(cold),
              requireGpu: !cold && engine === 'Chromium',
            });
          } else if (
            req.url === '/stage' &&
            req.method === 'POST' &&
            req.headers.origin === 'http://127.0.0.1:' + req.socket.localPort
          ) {
            let stage = '';
            for await (const chunk of req) {
              stage += chunk;
              if (stage.length > 64) throw new Error('Invalid fixture stage');
            }
            lastStage = stage;
            if (process.env.SANDBOX_BROWSER_TEST_PROGRESS) process.stdout.write(engine + ' · ' + stage + '\n');
            res.end();
            return;
          } else if (
            req.url === '/result' &&
            req.method === 'POST' &&
            req.headers.origin === 'http://127.0.0.1:' + req.socket.localPort
          ) {
            let result = '';
            for await (const chunk of req) {
              result += chunk;
              if (result.length > 8192) throw new Error('Oversized fixture result');
            }
            completion.resolve(JSON.parse(result));
            res.end();
            return;
          } else if (req.url === '/exchange' && req.method === 'POST' && exchange) {
            await exchangeCheckpoint(req, res, exchange, 'fixture_tests::exchange_darwin_checkpoint', 512 << 20);
            return;
          } else if (req.url === '/tests/browser-session.js' || isHostModule(req.url)) {
            mime = 'text/javascript';
            body = await readFile(new URL('..' + req.url, import.meta.url));
          } else if (files.has(req.url)) {
            body = await readFile(files.get(req.url));
          } else {
            res.writeHead(404).end();
            return;
          }
          res.writeHead(200, { 'Content-Type': mime }).end(body);
        } catch (error) {
          completion.reject(error);
          if (!res.headersSent) res.writeHead(500);
          res.end();
        }
      });
      server.listen(0, '127.0.0.1');
      await once(server, 'listening');
      t.after(() => {
        server.closeAllConnections();
        server.close();
      });
      const profile = await mkdtemp(join(tmpdir(), 'sandbox-guest-chrome-'));
      let owned;
      t.after(async () => {
        try {
          await owned?.stop();
        } catch (error) {
          t.diagnostic('Browser cleanup failed: ' + error.message);
          throw error;
        } finally {
          await rm(profile, { recursive: true, force: true, maxRetries: 3 });
        }
      });
      const url = 'http://127.0.0.1:' + server.address().port + '/';
      const args =
        engine === 'Firefox'
          ? ['-headless', '-no-remote', '-profile', profile, url]
          : [
              '--headless=new',
              '--no-first-run',
              '--disable-extensions',
              '--disable-background-networking',
              '--user-data-dir=' + profile,
              url,
            ];
      owned = new OwnedBrowserProcess(binary, args, { persistentGroupLeader: true });
      const { child } = owned;
      const closed =
        process.platform === 'win32'
          ? once(child, 'exit')
          : Promise.race([once(child, 'browser-exit'), once(child, 'exit')]);
      const timer = setTimeout(
        () => completion.reject(new Error('Browser device acceptance timed out during ' + lastStage)),
        580000,
      );
      try {
        const { ok, message, receipts } = await Promise.race([
          completion.promise,
          closed.then(() => {
            throw new Error(engine + ' exited before the guest receipt');
          }),
        ]);
        assert.ok(ok, message);
        if (cold) {
          assert.deepEqual(receipts, [
            {
              boot: 'cold',
              ramClones: 3,
              guest: 'Darwin arm64',
              moduleSha256: assets.module.sha256,
              original: '4134529375 20 /tmp/first-party-browser-state',
              portableFile: 'managed-update',
            },
          ]);
          t.diagnostic(JSON.stringify(receipts));
          return;
        }
        assert.deepEqual(
          receipts.filter((row) => row.cache).map((row) => row.cache),
          ['empty', 'offline'],
        );
        if (exchange) assert.ok(receipts.some((row) => row.portableFile === 'managed-update'));
        const devices = receipts.at(-1);
        if (devices.metal === 'unavailable') assert.equal(engine, 'Firefox');
        else {
          assert.match(devices.metal, /matmul 64x64: PASS/);
          assert.equal(devices.activeGpuCheckpoint, 'refused');
          assert.equal(devices.idleGpuCheckpoint, 'restored');
        }
        t.diagnostic(JSON.stringify(receipts));
      } finally {
        clearTimeout(timer);
      }
    },
  );
}
