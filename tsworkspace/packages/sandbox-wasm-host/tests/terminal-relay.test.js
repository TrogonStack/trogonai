import assert from 'node:assert/strict';
import { execFile } from 'node:child_process';
import { once } from 'node:events';
import { mkdtemp, rm, stat, writeFile } from 'node:fs/promises';
import { createServer } from 'node:http';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import test from 'node:test';
import { promisify } from 'node:util';

import { WebSocketServer } from 'ws';

import { installNetworkRelay } from './network-relay.js';

const run = promisify(execFile);
const {
  SANDBOX_CONSOLE_NATIVE: terminal,
  SANDBOX_ARM64_CORE: core,
  SANDBOX_ARM64_DISCOVERY_FIRMWARE: kernel,
  SANDBOX_ARM64_NETWORK_PENDING_FIRMWARE: pendingKernel,
} = process.env;

test(
  'standalone terminal enforces exact Wisp destinations for a guest HTTP request',
  {
    skip: !(terminal && core && kernel) && 'requires the terminal, its disk packer, ARM64 core and discovery firmware',
    timeout: 60000,
  },
  async (t) => {
    const dir = await mkdtemp(join(tmpdir(), 'terminal-relay-'));
    t.after(() => rm(dir, { recursive: true, force: true }));
    const raw = join(dir, 'raw'),
      initrd = join(dir, 'initrd'),
      disk = join(dir, 'disk');
    await writeFile(raw, Buffer.alloc(8192));
    await writeFile(initrd, Buffer.alloc(1));
    const suffix = process.platform === 'win32' ? '.exe' : '';
    const { stdout: digest } = await run(join(dirname(terminal), 'trogon-sandbox-pack-disk' + suffix), [
      '--input',
      raw,
      '--output',
      disk,
    ]);
    const server = createServer();
    const origin = 'https://console.example.org';
    const origins = [];
    server.on('upgrade', (request) => origins.push(request.headers.origin));
    const failure = Promise.withResolvers();
    const relay = installNetworkRelay(server, failure.reject);
    t.after(() => {
      relay.close();
      server.close();
    });
    server.listen(0, '127.0.0.1');
    await once(server, 'listening');
    for (const [path, grant, receipt] of [
      ['allowed', 'fixture.test:8080', 'HTTP guest received net-proof-ok'],
      ['address', '198.18.0.1:8080', 'relay refused'],
      ['port', 'fixture.test:8081', 'relay refused'],
    ]) {
      const { stdout } = await Promise.race([
        failure.promise,
        run(
          terminal,
          [
            '--module',
            core,
            '--disk',
            join(disk, 'disk.json'),
            '--disk-sha256',
            digest.trim(),
            '--wisp',
            'ws://127.0.0.1:' + server.address().port + '/relay/' + path,
            '--allow-tcp',
            grant,
            ...(path === 'allowed' ? ['--wisp-origin', origin] : []),
            '--timeout-seconds',
            '12',
            '--expect',
            receipt,
            'boot',
            '--kernel',
            kernel,
            '--initrd',
            initrd,
            '--memory-mib',
            '2',
          ],
          { timeout: 18000, signal: t.signal },
        ),
      ]);
      assert.ok(
        stdout.includes('DHCP ACK 10.0.2.15 gateway 10.0.2.2 DNS 10.0.2.3\nDNS fixture.test 198.18.0.1\n' + receipt),
        stdout,
      );
    }
    await Promise.race([relay.check(), failure.promise]);
    assert.deepEqual(origins, [origin, undefined, undefined]);
  },
);

test(
  'standalone terminal refuses a checkpoint while the guest awaits an HTTP response',
  {
    skip: !(terminal && core && pendingKernel) && 'requires the terminal, ARM64 core and pending-response firmware',
    timeout: 30000,
  },
  async (t) => {
    const dir = await mkdtemp(join(tmpdir(), 'terminal-relay-busy-'));
    t.after(() => rm(dir, { recursive: true, force: true }));
    const raw = join(dir, 'raw'),
      initrd = join(dir, 'initrd'),
      disk = join(dir, 'disk');
    const checkpoint = join(dir, 'must-not-exist.checkpoint');
    await writeFile(raw, Buffer.alloc(8192));
    await writeFile(initrd, Buffer.alloc(1));
    const suffix = process.platform === 'win32' ? '.exe' : '';
    const { stdout: digest } = await run(join(dirname(terminal), 'trogon-sandbox-pack-disk' + suffix), [
      '--input',
      raw,
      '--output',
      disk,
    ]);
    const server = createServer();
    const relay = new WebSocketServer({ server });
    const failure = Promise.withResolvers();
    const closed = Promise.withResolvers();
    const observed = [];
    const sockets = new Set();
    relay.on('error', failure.reject);
    relay.on('connection', (socket) => {
      sockets.add(socket);
      socket.on('error', failure.reject);
      socket.on('close', () => {
        sockets.delete(socket);
        closed.resolve();
      });
      socket.send(Buffer.from([3, 0, 0, 0, 0, 8, 0, 0, 0]));
      let stream;
      let request = '';
      let answered = false;
      socket.on('message', (packet, binary) => {
        try {
          assert.equal(binary, true);
          assert.ok(packet.length >= 5);
          const kind = packet[0],
            id = packet.readUInt32LE(1);
          if (kind === 1) {
            assert.equal(stream, undefined);
            assert.notEqual(id, 0);
            assert.equal(packet[5], 1);
            assert.equal(packet.readUInt16LE(6), 8080);
            assert.equal(packet.subarray(8).toString(), 'fixture.test');
            stream = id;
            observed.push('connect');
          } else if (kind === 2) {
            assert.equal(id, stream);
            request += packet.subarray(5).toString();
            if (request.includes('\r\n\r\n') && !answered) {
              assert.equal(request, 'GET /fixture HTTP/1.1\r\nHost: fixture.test:8080\r\nConnection: close\r\n\r\n');
              answered = true;
              observed.push('request');
              socket.send(
                Buffer.concat([
                  packet.subarray(0, 5),
                  Buffer.from('HTTP/1.1 200 OK\r\nContent-Length: 12\r\n\r\nnet-proof-'),
                ]),
              );
            }
          } else if (kind === 4) {
            observed.push('guest-close');
          } else {
            assert.fail('unexpected Wisp packet');
          }
        } catch (error) {
          failure.reject(error);
        }
      });
    });
    t.after(() => {
      for (const socket of sockets) socket.terminate();
      relay.close();
      server.close();
    });
    server.listen(0, '127.0.0.1');
    await once(server, 'listening');
    const result = await Promise.race([
      failure.promise,
      run(
        terminal,
        [
          '--module',
          core,
          '--disk',
          join(disk, 'disk.json'),
          '--disk-sha256',
          digest.trim(),
          '--wisp',
          'ws://127.0.0.1:' + server.address().port + '/relay/pending',
          '--allow-tcp',
          'fixture.test:8080',
          '--timeout-seconds',
          '12',
          '--expect',
          'HTTP response pending',
          '--save',
          checkpoint,
          'boot',
          '--kernel',
          pendingKernel,
          '--initrd',
          initrd,
          '--memory-mib',
          '2',
        ],
        { timeout: 18000, signal: t.signal },
      ).then(
        () => assert.fail('saved a checkpoint with an unfinished guest TCP response'),
        (error) => error,
      ),
    ]);
    assert.equal(result.code, 1);
    assert.ok(result.stdout.includes('HTTP response pending'), result.stdout);
    assert.match(result.stderr, /close guest network streams before saving a checkpoint/);
    await Promise.race([closed.promise, failure.promise]);
    assert.deepEqual(observed, ['connect', 'request']);
    await assert.rejects(stat(checkpoint), { code: 'ENOENT' });
  },
);
