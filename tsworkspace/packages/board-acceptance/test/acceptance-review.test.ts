import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import http from 'node:http';
import https from 'node:https';
import { test } from 'node:test';

import { acceptanceReportSchema, runAcceptance } from '../scripts/acceptance.ts';

const source = { revision: '0'.repeat(40), dirty: true };
const runner = new URL('../scripts/acceptance.ts', import.meta.url).href;

function faultRun(body: string, importProbe = false) {
  const output = execFileSync(
    process.execPath,
    [
      '--input-type=module',
      '-e',
      `
    import { registerHooks } from 'node:module';
    import net from 'node:net';
    import http from 'node:http';
    import https from 'node:https';
    import tls from 'node:tls';
    import dns from 'node:dns';
    import dgram from 'node:dgram';
    const hostingUrl = import.meta.resolve('@trogonai/board-hosting');
    const sdkUrl = import.meta.resolve('@vercel/board/sync');
    const escaped = () => { throw new Error('escaped_network_guard'); };
    net.Socket.prototype.connect = escaped;
    dns.lookup = escaped;
    dns.promises.lookup = escaped;
    dgram.Socket.prototype.send = escaped;
    const tracked = [
      [globalThis, 'fetch'], [http, 'get'], [http, 'request'], [https, 'get'], [https, 'request'],
      [net, 'connect'], [net, 'createConnection'], [net.Socket.prototype, 'connect'],
      [tls, 'connect'], [dns, 'lookup'], [dns.promises, 'lookup'],
      [dns.Resolver.prototype, 'resolve4'], [dns.promises.Resolver.prototype, 'resolve4'],
      [dgram.Socket.prototype, 'connect'], [dgram.Socket.prototype, 'send'],
    ].map(([target, name]) => [target, name, target[name]]);
    registerHooks({
      load(url, context, nextLoad) {
        const result = nextLoad(url, context);
        if (url === hostingUrl) {
          return { ...result, source: String(result.source)
            .replace('export function trogonBoard(', 'function actualTrogonBoard(')
            + ${JSON.stringify(body)} };
        }
        if (${importProbe} && url === sdkUrl) {
          return { ...result, source: \`
            import probeHttp from 'node:http';
            import probeHttps from 'node:https';
            import probeNet from 'node:net';
            import probeTls from 'node:tls';
            import probeDns from 'node:dns';
            import probeDgram from 'node:dgram';
            const probeSocket = probeDgram.createSocket('udp4');
            globalThis.acceptanceImportProbe = [];
            for (const attempt of [
              () => probeHttp.get('http://127.0.0.1:1'),
              () => probeHttps.get('https://127.0.0.1:1'),
              () => probeNet.connect(1, '127.0.0.1'),
              () => probeTls.connect(1, '127.0.0.1'),
              () => probeDns.lookup('mock.invalid', () => {}),
              () => probeDns.promises.lookup('mock.invalid'),
              () => probeSocket.send('mock', 1, '127.0.0.1'),
            ]) {
              try { attempt(); } catch (error) { globalThis.acceptanceImportProbe.push(error.message); }
            }
            probeSocket.close();
          \` + String(result.source) };
        }
        return result;
      }
    });
    const { runAcceptance } = await import(${JSON.stringify(runner)});
    const report = await runAcceptance({ source: ${JSON.stringify(source)} });
    process.stdout.write(JSON.stringify({ report, probe: globalThis.acceptanceImportProbe, restored: tracked.every(([target, name, original]) => target[name] === original) }));
  `,
    ],
    { cwd: new URL('..', import.meta.url), encoding: 'utf8', timeout: 30_000 },
  );
  const result = JSON.parse(output);
  assert.equal(result.restored, true, 'every guarded function must be restored after the run');
  return { report: acceptanceReportSchema.parse(result.report), probe: result.probe };
}

test('overlapping exported acceptance runs restore the original network functions', async () => {
  const original = { fetch: globalThis.fetch, http: http.request, https: https.request };
  try {
    const reports = await Promise.all([runAcceptance({ source }), runAcceptance({ source })]);
    assert.deepEqual(
      reports.map(({ status }) => status),
      ['passed', 'passed'],
    );
    assert.equal(globalThis.fetch, original.fetch);
    assert.equal(http.request, original.http);
    assert.equal(https.request, original.https);
  } finally {
    globalThis.fetch = original.fetch;
    http.request = original.http;
    https.request = original.https;
  }
});

test('unexpected code-shaped diagnostics do not become report failure categories', () => {
  const { report } = faultRun(`
    export function trogonBoard(options) {
      const mounted = actualTrogonBoard(options);
      mounted.backend.runWatchers = async () => { throw new Error('unrelated_failure'); };
      return mounted;
    }
  `);
  assert.equal(report.scenarios.find(({ id }) => id === 'slack_post')?.failure, 'scenario_failed');
});

test('acceptance rejects a receipt committed after its successful acknowledgment', () => {
  const { report } = faultRun(`
    export function trogonBoard(options) {
      const transport = options.gateway.fetch;
      const pending = [];
      options.gateway.fetch = async (input, init) => {
        const request = new Request(input, init);
        const path = new URL(request.url).pathname;
        if (path.endsWith('/sync/receipts')) {
          pending.push(request);
          return Response.json({ ok: true });
        }
        const response = await transport(request);
        if (path.includes('/watchers/matches/') && path.endsWith('/ack'))
          for (const receipt of pending.splice(0)) await transport(receipt);
        return response;
      };
      return actualTrogonBoard(options);
    }
  `);
  assert.equal(
    report.scenarios.find(({ id }) => id === 'slack_provider_normalization')?.failure,
    'outbound_receipt_committed_before_successful_ack',
  );
});

test('the offline guard covers SDK imports across HTTP, TCP, TLS, DNS and UDP paths', () => {
  const { report, probe } = faultRun(
    `
    export { actualTrogonBoard as trogonBoard };
  `,
    true,
  );
  assert.deepEqual(probe, Array(7).fill('network_is_disabled'));
  assert.equal(report.scenarios.find(({ id }) => id === 'network_boundary')?.status, 'failed');
});

test('an SDK import failure restores the guard and releases the next queued call', () => {
  const output = execFileSync(
    process.execPath,
    [
      '--input-type=module',
      '-e',
      `
    import { registerHooks } from 'node:module';
    import http from 'node:http';
    import net from 'node:net';
    const hostingUrl = import.meta.resolve('@trogonai/board-hosting');
    const original = { fetch: globalThis.fetch, get: http.get, connect: net.Socket.prototype.connect };
    registerHooks({
      load(url, context, nextLoad) {
        if (url === hostingUrl) throw new Error('injected_import_failure');
        return nextLoad(url, context);
      }
    });
    const { runAcceptance } = await import(${JSON.stringify(runner)});
    const results = await Promise.allSettled([
      runAcceptance({ source: ${JSON.stringify(source)} }),
      runAcceptance({ source: ${JSON.stringify(source)} }),
    ]);
    process.stdout.write(JSON.stringify({
      statuses: results.map(({ status }) => status),
      restored: globalThis.fetch === original.fetch && http.get === original.get && net.Socket.prototype.connect === original.connect,
    }));
  `,
    ],
    { cwd: new URL('..', import.meta.url), encoding: 'utf8', timeout: 30_000 },
  );
  const result = JSON.parse(output);
  assert.deepEqual(result.statuses, ['rejected', 'rejected']);
  assert.equal(result.restored, true);
});

test('a partially installed guard rolls back before releasing its queued caller', () => {
  const output = execFileSync(
    process.execPath,
    [
      '--input-type=module',
      '-e',
      `
    import tls from 'node:tls';
    import http from 'node:http';
    import net from 'node:net';
    const { runAcceptance } = await import(${JSON.stringify(runner)});
    const original = { fetch: globalThis.fetch, get: http.get, connect: net.Socket.prototype.connect };
    const define = Object.defineProperty;
    let injected = false;
    Object.defineProperty = (target, name, descriptor) => {
      if (target === tls && name === 'connect' && !injected) {
        injected = true;
        throw new Error('injected_guard_setup_failure');
      }
      return define(target, name, descriptor);
    };
    let rejected = false;
    let restored;
    try {
      await runAcceptance({ source: ${JSON.stringify(source)} });
    } catch (error) {
      rejected = error.message === 'injected_guard_setup_failure';
    } finally {
      Object.defineProperty = define;
      restored = globalThis.fetch === original.fetch && http.get === original.get && net.Socket.prototype.connect === original.connect;
    }
    const following = await runAcceptance({ source: ${JSON.stringify(source)} });
    process.stdout.write(JSON.stringify({ rejected, restored, following: following.status }));
  `,
    ],
    { cwd: new URL('..', import.meta.url), encoding: 'utf8', timeout: 30_000 },
  );
  assert.deepEqual(JSON.parse(output), { rejected: true, restored: true, following: 'passed' });
});
