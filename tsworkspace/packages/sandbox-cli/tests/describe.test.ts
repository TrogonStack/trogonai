import { mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { runCli } from '../src/cli.js';
import { startStatusGateway, statusFixtureCredential as fixtureCredential, type StatusGateway } from './harness.js';

const offering = {
  display_name: 'E2B',
  isolation_tier: 'micro_vm',
  image: { kinds: ['container'], default: null },
  network: { deny_all: false, enforcement: 'none' },
  limits: { max_lifetime_seconds: null },
  actions: { shell: true, files: false, terminal: true, pause: true, snapshot: false, expose_ports: false },
  create_spec: { memory_mib: 512, boot_mode: 'bare' },
};

function describeArgv(gateway: StatusGateway): string[] {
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
    'describe',
  ];
}

describe('sandbox describe', () => {
  let configHome: string;
  let previousExitCode: typeof process.exitCode;
  let stdoutSpy: ReturnType<typeof vi.spyOn>;

  beforeEach(() => {
    previousExitCode = process.exitCode;
    configHome = mkdtempSync(join(tmpdir(), 'sandbox-cli-describe-'));
    vi.stubEnv('SANDBOX_CLI_CONFIG_HOME', configHome);
    stdoutSpy = vi.spyOn(process.stdout, 'write').mockImplementation(() => true);
  });

  afterEach(() => {
    process.exitCode = previousExitCode;
    vi.unstubAllEnvs();
    vi.restoreAllMocks();
    rmSync(configHome, { recursive: true, force: true });
  });

  function receipt() {
    return JSON.parse(stdoutSpy.mock.calls.map((call: unknown[]) => call[0]).join(''));
  }

  it('reports providers with live workers, drops unknown fields and reads a missing action as false', async () => {
    const { expose_ports: _omitted, ...statedActions } = offering.actions;
    await using gateway = await startStatusGateway({
      result: {
        providers: [
          {
            kind: 'e2b',
            live_workers: 2,
            offering: { ...offering, actions: statedActions, secret: fixtureCredential },
          },
          { kind: 'modal', live_workers: 0, offering: null },
          { kind: 'future_provider', live_workers: 1, offering },
        ],
      },
    });
    expect(await runCli(describeArgv(gateway))).toBe(0);
    expect(receipt()).toEqual({
      version: 1,
      connection: 'connected',
      offerings: [{ provider: 'e2b', live_workers: 2, ...offering }],
    });
    await gateway.closed;
  });

  it.each([
    { providers: [{ kind: 'e2b', live_workers: 0 }] },
    { providers: [{ kind: 'e2b', live_workers: 1 }] },
    { providers: [{ kind: 'e2b', live_workers: 1, offering: { ...offering, display_name: '\u001b[2J' } }] },
  ])('reports an older or malformed gateway as unsupported %#', async (result) => {
    await using gateway = await startStatusGateway({ result });
    expect(await runCli(describeArgv(gateway))).toBe(1);
    expect(receipt()).toEqual({ version: 1, connection: 'unsupported', offerings: [] });
    await gateway.closed;
  });
});
