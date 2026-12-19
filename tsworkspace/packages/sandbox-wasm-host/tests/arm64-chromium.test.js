import assert from 'node:assert/strict';
import { once } from 'node:events';
import { mkdtemp, readFile, rm } from 'node:fs/promises';
import { createServer } from 'node:http';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';

import { isHostModule } from './browser-fixture.js';
import { exchangeCheckpoint } from './checkpoint-exchange.js';
import { OwnedBrowserProcess } from './owned-browser-process.js';
import { SafariWebDriver } from './safari-webdriver.js';

const {
  SANDBOX_CHROME,
  SANDBOX_FIREFOX,
  SANDBOX_SAFARI,
  SANDBOX_ARM64_CORE: core,
  SANDBOX_ARM64_FIRMWARE: firmware,
} = process.env;
const safari = SANDBOX_SAFARI === '1';
if (safari && (SANDBOX_CHROME || SANDBOX_FIREFOX)) throw new Error('Select Safari separately from Chrome or Firefox');
const browser = safari ? 'Safari' : SANDBOX_FIREFOX ? 'Firefox' : 'Chromium';
const executable = SANDBOX_FIREFOX || SANDBOX_CHROME;

function browserArgs(profile, url) {
  if (SANDBOX_FIREFOX) {
    const headless = process.env.SANDBOX_FIREFOX_HEADLESS === '1' ? ['-headless'] : [];
    return [...headless, '-no-remote', '-profile', profile, url];
  }
  return [
    '--headless=new',
    '--no-first-run',
    '--disable-extensions',
    '--disable-background-networking',
    '--user-data-dir=' + profile,
    url,
  ];
}

const networkFirmware = process.env.SANDBOX_ARM64_NETWORK_FIRMWARE;
for (const [name, guest, page] of [
  [
    'assembled Mach-O code and independent UART forks',
    firmware,
    process.env.SANDBOX_WASMTIME_CHECKPOINT_TEST ? '/?exchange' : '/',
  ],
  ['DHCP, DNS and a hostname-granted relay request', process.env.SANDBOX_ARM64_DISCOVERY_FIRMWARE, '/?network-relay'],
  ['an HTTP request over the guest PCI Ethernet device', networkFirmware, '/?network'],
  ['the guest PCI GPU shared-memory and completion queues', process.env.SANDBOX_ARM64_GPU_FIRMWARE, '/?gpu'],
  ['a guest-submitted Metal kernel on WebGPU', process.env.SANDBOX_ARM64_GPU_COMPUTE_FIRMWARE, '/?gpu-compute'],
  [
    'guest-submitted 64 by 64 matrix multiplication on WebGPU',
    process.env.SANDBOX_ARM64_GPU_MATRIX_FIRMWARE,
    '/?gpu-matrix',
  ],
  ['a guest-submitted tiled matrix through PCI', process.env.SANDBOX_ARM64_GPU_TILED_MATRIX_FIRMWARE, '/?gpu-tiled'],
  ['a tiled Metal matrix on hardware WebGPU', process.env.SANDBOX_ARM64_TILED_METAL_LIBRARY, '/?metal-tiled'],
  ['compiled Metal kernels on WebGPU', process.env.SANDBOX_ARM64_METAL_LIBRARY, '/?metal'],
]) {
  test(
    'the ARM64 interpreter runs ' + name + ' in ' + browser,
    {
      skip:
        !((safari || executable) && core && guest) &&
        'requires a browser executable, the Rust core and matching firmware',
      timeout: 60000,
    },
    async (t) => {
      const done = Promise.withResolvers();
      const profile = await mkdtemp(join(tmpdir(), 'arm64-core-' + browser.toLowerCase() + '-'));
      let child;
      let owned;
      t.after(async () => {
        try {
          await owned?.stop();
        } finally {
          await rm(profile, { recursive: true, force: true, maxRetries: 3 });
        }
      });
      const server = createServer(async (req, res) => {
        try {
          const path = req.url;
          if (path === '/result' && req.method === 'POST') {
            let outcome = '';
            for await (const chunk of req) outcome += chunk;
            res.end();
            done.resolve(outcome);
          } else if (path === '/exchange' && req.method === 'POST' && process.env.SANDBOX_WASMTIME_CHECKPOINT_TEST) {
            await exchangeCheckpoint(
              req,
              res,
              process.env.SANDBOX_WASMTIME_CHECKPOINT_TEST,
              'exchange_browser_checkpoint',
              8 << 20,
            );
          } else if (path === page) {
            const driver = page.startsWith('/?gpu') ? 'arm64-gpu-firmware' : 'arm64-firmware';
            res
              .writeHead(200, { 'Content-Type': 'text/html' })
              .end('<script type="module" src="/tests/' + driver + '.js"></script>');
          } else if (path === '/core' || path === '/firmware') {
            res.end(await readFile(path === '/core' ? core : guest));
          } else if (
            path === '/tests/arm64-firmware.js' ||
            path === '/tests/arm64-gpu-firmware.js' ||
            path === '/tests/metal-translation.js' ||
            isHostModule(path)
          ) {
            res
              .writeHead(200, { 'Content-Type': 'text/javascript' })
              .end(await readFile(new URL('..' + path, import.meta.url)));
          } else {
            res.writeHead(404).end();
          }
        } catch (error) {
          res.writeHead(500).end();
          done.reject(error);
        }
      });
      let relay;
      if (page === '/?network-relay') {
        const { installNetworkRelay } = await import('./network-relay.js');
        relay = installNetworkRelay(server, done.reject);
        t.after(() => relay.close());
      }
      server.listen(0, '127.0.0.1');
      await once(server, 'listening');
      t.after(() => {
        server.closeAllConnections();
        server.close();
      });
      const url = 'http://127.0.0.1:' + server.address().port + page;
      const deadline = setTimeout(() => done.reject(new Error('Browser firmware receipt timed out')), 45000);
      t.after(() => clearTimeout(deadline));
      let closed;
      if (safari) {
        owned = new SafariWebDriver();
        await Promise.race([owned.open(url), done.promise.then(() => {})]);
        closed = owned.closed;
      } else {
        owned = new OwnedBrowserProcess(executable, browserArgs(profile, url), {
          persistentGroupLeader: process.platform !== 'win32',
          onCustody: (receipt) => t.diagnostic('browser-process ' + JSON.stringify(receipt)),
        });
        child = owned.child;
        child.on('error', done.reject);
        closed =
          process.platform === 'win32'
            ? once(child, 'exit')
            : Promise.race([once(child, 'browser-exit'), once(child, 'exit')]);
      }
      const outcome = await Promise.race([
        done.promise,
        closed.then(() => {
          throw new Error(browser + ' exited before the firmware receipt');
        }),
      ]);
      if (page === '/?metal' || page === '/?metal-tiled') {
        assert.ok(outcome.startsWith('{'), outcome);
        const receipt = JSON.parse(outcome);
        assert.equal(receipt.status, 'pass');
        assert.equal(receipt.checkedMatrixElements, 4096);
        if (page === '/?metal-tiled') {
          assert.equal(receipt.matrixKernel, 'multiply_matrices_tiled');
          assert.deepEqual(receipt.matrixWorkgroups, [4, 4, 1]);
          assert.deepEqual(receipt.matrixWorkgroupSize, [16, 16, 1]);
        }
        t.diagnostic('WebGPU adapter ' + receipt.vendor + ' ' + receipt.architecture);
      } else {
        assert.equal(outcome, 'pass');
        await relay?.check();
      }
    },
  );
}
