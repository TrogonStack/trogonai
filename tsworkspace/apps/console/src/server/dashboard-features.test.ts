import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

import { expect, it, onTestFinished } from 'vitest';

import { parseDashboardFeatures } from '../lib/dashboard-features';
import { DashboardConfigError, dashboardOptions, loadDashboardFeatures } from './dashboard-features';
import { fixture, json, origin, personal, session } from './testing/local-backend';

const gateway = '172.16.0.1';
const read = { method: 'GET', cookie: session };
const capabilities = '/api/capabilities';
const config = (enabled: unknown) => ({ kind: 'DashboardFeatures', spec: { enabled } });

function configFile() {
  const root = mkdtempSync(join(tmpdir(), 'dashboard-config-'));
  onTestFinished(() => rmSync(root, { recursive: true, force: true }));
  return join(root, 'dashboard.toml');
}

const document = (enabled: string[]) => `kind = "DashboardFeatures"\n[spec]\nenabled = ${JSON.stringify(enabled)}`;

it('reads an explicit TOML file once at startup and replaces the complete list on restart', () => {
  const file = configFile();
  const args = ['--dashboard-config', file];
  writeFileSync(file, document(['provider-settings', 'gateway']));
  const first = dashboardOptions(args);
  expect([...first.features]).toEqual(['provider-settings', 'gateway']);
  writeFileSync(file, document(['board']));
  expect([...first.features]).toEqual(['provider-settings', 'gateway']);
  expect([...dashboardOptions(args).features]).toEqual(['board']);
  writeFileSync(file, document([]));
  const managed = { allowMkcert: true };
  expect(dashboardOptions(['--mkcert', ...args], managed)).toEqual({ features: new Set(), development: true });
  expect(() => dashboardOptions(['--mkcert', '--mkcert', ...args], managed)).toThrow(DashboardConfigError);
  expect(() => dashboardOptions([...args, ...args])).toThrow(DashboardConfigError);
  expect(() => dashboardOptions(['--dashboard-config'])).toThrow(DashboardConfigError);
  expect(() => dashboardOptions(['--mkcert', ...args])).toThrow(DashboardConfigError);
  expect(() => dashboardOptions(['--enabled', 'board'])).toThrow(DashboardConfigError);
});

it('rejects missing, unreadable and malformed configuration without disclosing its contents', () => {
  const file = configFile();
  expect(() => loadDashboardFeatures(file)).toThrow(DashboardConfigError);
  expect(() => loadDashboardFeatures(join(file, '..'))).toThrow(DashboardConfigError);
  for (const source of [
    '',
    'kind = "DashboardFeatures"',
    '[spec]\nenabled = ["board"]',
    'kind = "DashboardFeatures"\n[spec]\nenabled = "board"',
    'kind = "DashboardFeatures"\n[spec]\nenabled = [{board = true}]',
    'kind = "DashboardFeatures"\n[spec]\nenabled = ["board", 1]',
    document(['board']) + '\nenabled = []',
    document(['board']) + '\nextra = true',
    'extra = true\n' + document(['board']),
    document(['board']).replace('DashboardFeatures', 'Other'),
    document(['board', 'unknown']),
    document(['board', 'board']),
    ...['gateway', 'worker-access', 'request-history', 'setup', 'sample-dashboard', 'team-membership'].map((name) =>
      document([name]),
    ),
    document(['team-membership', 'provider-settings']),
    JSON.stringify(config(['board'])),
    new Uint8Array([0xff]),
  ]) {
    writeFileSync(file, source);
    expect(() => loadDashboardFeatures(file)).toThrow(
      new DashboardConfigError('Cannot read dashboard configuration. Check the TOML file and enabled modules.'),
    );
  }
});

it('keeps the public capabilities contract strict even though configuration is TOML', () => {
  for (const value of [
    null,
    {},
    ['DashboardFeatures', [['board']]],
    { kind: 'DashboardFeatures', spec: [['board']] },
    config(['board', null]),
    config([{ board: null }]),
    config(['board', 'board']),
    config(['unknown']),
    config(['team-membership']),
    config(['team-membership', 'provider-settings']),
    { ...config(['board']), kind: 'Other' },
    { ...config(['board']), extra: true },
    { kind: 'DashboardFeatures', spec: { enabled: ['board'], extra: true } },
  ])
    expect(() => parseDashboardFeatures(value)).toThrow();
  expect([...parseDashboardFeatures(config(['board', 'provider-settings', 'gateway']))]).toEqual([
    'board',
    'provider-settings',
    'gateway',
  ]);
  expect([...parseDashboardFeatures(config(['teams', 'team-membership']))]).toEqual(['teams', 'team-membership']);
});

it.each([false, true])('keeps all Console surfaces off with no Console opt-in (board=%s)', async (board) => {
  const { send, calls } = await fixture(
    (_, res) => res.writeHead(500).end(),
    origin,
    gateway,
    undefined,
    board ? ['board'] : [],
  );
  for (const path of ['/-/liveness', '/-/readiness']) {
    expect(await send(path, { method: 'GET' })).toMatchObject({ status: 200, text: '' });
  }
  expect((await send('/healthz', read)).status).toBe(404);
  for (const path of [
    '/',
    '/provider-settings?view=personal',
    '/gateway',
    '/setup',
    '/projects',
    '/board',
    '/assets/login.js',
    '/assets/runtime.js',
    '/assets/settings.js',
    '/assets/route.js',
    capabilities,
    '/auth/callback?code=fake',
    '/auth/provider/callback',
    '/auth/config',
    '/.well-known/trogonai-authentication',
    '/__console/llm-gateway',
  ]) {
    for (const method of ['GET', 'HEAD'])
      expect(await send(path, { ...read, method })).toMatchObject({ status: 404, text: '' });
  }
  for (const path of [
    '/auth/login',
    '/auth/session',
    '/auth/chatgpt/connect',
    '/auth/provider/status',
    '/auth/chatgpt/workers',
    '/auth/chatgpt/worker-access',
    '/auth/provider/ledger',
  ]) {
    expect((await send(path, { cookie: session })).status).toBe(404);
  }
  expect(calls).toEqual([]);
});

it('denies disabled direct links, split chunks, gateway probes and actions before any backend call', async () => {
  const { send, calls } = await fixture((_, res) => res.writeHead(500).end(), origin, gateway, undefined, [
    'provider-settings',
  ]);
  for (const path of [
    '/gateway/',
    '/setup',
    '/providers',
    '/teams',
    '/environments',
    '/projects/a?demo=true',
    '/keys/migrations/new',
    '/secrets/credentials/key',
    '/sources/webhooks/x',
    '/schedules',
    '/workspaces',
    '/assets/demo-test.js',
    '/assets/route.js',
    '/assets/gateway.js',
    '/assets/setup.js',
    '/assets/workers.js',
    '/assets/traces.js',
    '/assets/ledger.js',
    '/__console/llm-gateway',
  ]) {
    for (const cookie of [undefined, session]) {
      expect(await send(path, { method: 'GET', cookie })).toMatchObject({ status: 404, text: '' });
    }
  }
  for (const path of [
    '/auth/provider/ledger',
    '/auth/chatgpt/ledger',
    '/auth/chatgpt/workers',
    '/auth/chatgpt/worker-access',
  ]) {
    expect((await send(path, { cookie: session })).status).toBe(404);
  }
  expect((await send('/provider-settings?demo=true', read)).status).toBe(200);
  expect(calls).toEqual([]);
});

it('queries the current Console session before disclosing only supported, enabled modules', async () => {
  let status = 204;
  const { send, calls } = await fixture(
    (_, res) => res.writeHead(status, { 'x-trogonai-session-seconds': '300' }).end(),
    origin,
    gateway,
    undefined,
    ['board', 'provider-settings', 'gateway'],
  );
  expect((await send(capabilities, { method: 'GET' })).status).toBe(401);
  expect((await send(capabilities, { cookie: session })).status).toBe(405);
  expect((await send(capabilities + '?demo=true', read)).status).toBe(400);
  expect((await send(capabilities, { ...read, site: 'cross-site' })).status).toBe(403);
  expect(calls).toEqual([]);
  expect(await send(capabilities, read)).toMatchObject({
    status: 200,
    headers: { 'cache-control': 'no-store' },
    data: config(['provider-settings', 'gateway']),
  });
  expect((await send('/gateway', read)).status).toBe(200);
  expect((await send('/assets/gateway.js', read)).status).toBe(200);
  expect((await send('/assets/setup.js', read)).status).toBe(404);
  for (status of [401, 403, 503]) expect(await send(capabilities, read)).toMatchObject({ status, text: '' });
  for (const call of calls) expect(call.path).toBe('/auth/session');
});

it('keeps active accounts and worker controls usable without exposing request history or changing the grant', async () => {
  const connectionId = 'x'.repeat(43);
  const workers = ['worker-a', 'worker-b', 'worker-c'].map((agent) => ({ agent, revision: '1', access: 'models' }));
  const { send, call, calls } = await fixture(
    ({ path }, res) => {
      if (path.endsWith('/status')) return json(res, { state: 'active', connectionId });
      if (path.endsWith('/models')) return json(res, { models: [{ slug: 'example' }] });
      if (path.endsWith('/workers'))
        return json(res, {
          workers,
          activity: [{ agent: 'worker-a', decision: 'allow', operation: 'models', occurredAt: '2026-01-01T00:00:00Z' }],
        });
      res.writeHead(500).end();
    },
    origin,
    gateway,
    undefined,
    ['provider-settings', 'worker-access'],
  );
  expect((await call('status')).data).toMatchObject({ state: 'active', connectionId, traces: [], models: ['example'] });
  const account = personal + '&connectionId=' + connectionId;
  expect((await call('workers', account)).data).toEqual({ workers, activity: null });
  expect((await call('ledger', account)).status).toBe(404);
  expect((await send('/assets/traces.js', read)).status).toBe(404);
  expect(calls.map(({ path }) => path)).toEqual([
    '/auth/chatgpt/status',
    '/auth/chatgpt/models',
    '/auth/chatgpt/workers',
  ]);
});
