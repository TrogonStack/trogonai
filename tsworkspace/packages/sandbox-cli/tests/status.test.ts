import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { runCli } from '../src/cli.js';
import { resolveConfigPath, writeConfig } from '../src/config.js';
import {
  startStatusGateway,
  statusFixtureCredential as fixtureCredential,
  statusFixtureToken as fixtureToken,
  statusFixtureTenant as fixtureTenant,
  type StatusGateway,
} from './harness.js';

function statusArgv(gateway: StatusGateway): string[] {
  return [
    'node',
    'sandbox',
    '--gateway-http',
    gateway.httpUrl,
    '--gateway-ws',
    gateway.wsUrl,
    '--api-key',
    fixtureCredential,
    '--json',
    'status',
  ];
}

describe('sandbox status', () => {
  let configHome: string;
  let previousExitCode: typeof process.exitCode;
  let stdoutSpy: ReturnType<typeof vi.spyOn>;
  let stderrSpy: ReturnType<typeof vi.spyOn>;

  beforeEach(() => {
    previousExitCode = process.exitCode;
    configHome = mkdtempSync(join(tmpdir(), 'sandbox-cli-status-'));
    vi.stubEnv('SANDBOX_CLI_CONFIG_HOME', configHome);
    stdoutSpy = vi.spyOn(process.stdout, 'write').mockImplementation(() => true);
    stderrSpy = vi.spyOn(process.stderr, 'write').mockImplementation(() => true);
  });

  afterEach(() => {
    process.exitCode = previousExitCode;
    vi.unstubAllEnvs();
    vi.restoreAllMocks();
    rmSync(configHome, { recursive: true, force: true });
  });

  function receipt() {
    expect(stderrSpy.mock.calls).toEqual([]);
    return JSON.parse(stdoutSpy.mock.calls.map((call: unknown[]) => call[0]).join(''));
  }

  it('uses the named profile, reads capabilities only, and discards private response fields', async () => {
    await using gateway = await startStatusGateway({
      result: {
        providers: [
          {
            kind: 'e2b',
            live_workers: 2,
            worker_capabilities: 7,
            isolation_tiers: ['micro_vm'],
            apiKey: fixtureCredential,
            tenant: fixtureTenant,
            offering: { display_name: 'E2B', actions: { shell: true } },
          },
        ],
        token: fixtureToken,
      },
    });
    writeConfig(resolveConfigPath(), {
      profiles: {
        observed: {
          gatewayHttp: gateway.httpUrl,
          gatewayWs: gateway.wsUrl,
          apiKey: fixtureCredential,
          tenant: fixtureTenant,
        },
      },
    });

    const exitCode = await runCli(['node', 'sandbox', '--profile', 'observed', '--json', 'status']);

    expect(exitCode).toBe(0);
    expect(receipt()).toEqual({ version: 1, connection: 'connected', providers: [{ kind: 'e2b', live_workers: 2 }] });
    expect(gateway.requests).toEqual([{ method: 'POST', url: '/v1/sessions', authenticated: true }]);
    expect(gateway.frames.map(({ tool, payload }) => ({ tool, payload }))).toEqual([
      { tool: 'sandbox_list_capabilities', payload: {} },
    ]);
    await gateway.closed;
  });

  it.each([{ providers: [] }, { providers: [{ kind: 'e2b', live_workers: 0 }] }])(
    'reports a reachable gateway without claiming worker capacity %#',
    async ({ providers }) => {
      await using gateway = await startStatusGateway({ result: { providers } });
      expect(await runCli(statusArgv(gateway))).toBe(0);
      expect(receipt()).toEqual({ version: 1, connection: 'connected', providers });
      await gateway.closed;
    },
  );

  it.each([
    null,
    { providers: null },
    { providers: [{ kind: 'e2b', live_workers: -1 }] },
    { providers: [{ kind: 'e2b', live_workers: 0.5 }] },
    { providers: [{ kind: 'e2b', live_workers: Number.MAX_SAFE_INTEGER + 1 }] },
    { providers: [{ kind: fixtureCredential, live_workers: 1 }] },
    {
      providers: [
        { kind: 'e2b', live_workers: 1 },
        { kind: 'e2b', live_workers: 1 },
      ],
    },
  ])('rejects invalid capability receipts without forwarding remote fields %#', async (result) => {
    await using gateway = await startStatusGateway({ result });
    expect(await runCli(statusArgv(gateway))).toBe(1);
    expect(receipt()).toEqual({ version: 1, connection: 'unsupported', providers: [] });
    expect(gateway.frames.map(({ tool }) => tool)).toEqual(['sandbox_list_capabilities']);
    await gateway.closed;
  });

  it.each([
    ['unknown_tool', 'unsupported'],
    ['permission_denied', 'unreachable'],
  ])('sanitizes %s gateway errors into %s', async (code, connection) => {
    await using gateway = await startStatusGateway({
      error: { code, message: `${fixtureCredential} ${fixtureToken} ${fixtureTenant}` },
    });
    expect(await runCli(statusArgv(gateway))).toBe(1);
    expect(receipt()).toEqual({ version: 1, connection, providers: [] });
    await gateway.closed;
  });

  it('sanitizes HTTP session failures without opening a resource connection', async () => {
    await using gateway = await startStatusGateway({ sessionStatus: 503 });
    expect(await runCli(statusArgv(gateway))).toBe(1);
    expect(receipt()).toEqual({ version: 1, connection: 'unreachable', providers: [] });
    expect(gateway.frames).toEqual([]);
  });

  it('returns safe missing-profile and invalid-config receipts before connecting', async () => {
    expect(await runCli(['node', 'sandbox', '--profile', 'missing', '--json', 'status'])).toBe(1);
    expect(receipt()).toEqual({ version: 1, connection: 'configuration-error', providers: [] });
    stdoutSpy.mockClear();
    writeConfig(resolveConfigPath(), { profiles: {} });
    writeFileSync(resolveConfigPath(), `${fixtureCredential} invalid JSON`);
    expect(await runCli(['node', 'sandbox', '--json', 'status'])).toBe(1);
    expect(receipt()).toEqual({ version: 1, connection: 'configuration-error', providers: [] });
  });

  it('rejects credential-bearing gateway URLs without printing them or making a request', async () => {
    await using gateway = await startStatusGateway();
    writeConfig(resolveConfigPath(), {
      profiles: {
        invalid: {
          gatewayHttp: `${gateway.httpUrl}?token=${fixtureToken}`,
          gatewayWs: gateway.wsUrl,
          apiKey: fixtureCredential,
        },
      },
    });
    expect(await runCli(['node', 'sandbox', '--profile', 'invalid', '--json', 'status'])).toBe(1);
    expect(receipt()).toEqual({ version: 1, connection: 'configuration-error', providers: [] });
    expect(gateway.requests).toEqual([]);
    expect(gateway.frames).toEqual([]);
  });
});
