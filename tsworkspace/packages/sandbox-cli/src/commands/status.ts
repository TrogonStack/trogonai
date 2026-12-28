import {
  providerKindSchema,
  SandboxWsError,
  type ProviderKind,
  type SandboxWsClient,
} from '@trogonai/sandbox-ws-client';
import { Command } from 'commander';

import { connectClient, resolveConnection, type GlobalOptions } from '../context.js';
import { printJson, printTable } from '../output.js';

export type Connection = 'connected' | 'configuration-error' | 'unreachable' | 'unsupported';
type ProviderPresence = { kind: ProviderKind; live_workers: number };
type ServiceStatus = { version: 1; connection: Connection; providers: ProviderPresence[] };

function failedStatus(connection: Exclude<Connection, 'connected'>): ServiceStatus {
  return { version: 1, connection, providers: [] };
}

export function validConnection(global: GlobalOptions): boolean {
  try {
    const connection = resolveConnection(global);
    const http = new URL(connection.gatewayHttp);
    const ws = new URL(connection.gatewayWs);
    return (
      typeof connection.apiKey === 'string' &&
      connection.apiKey.trim().length > 0 &&
      ['http:', 'https:'].includes(http.protocol) &&
      ['ws:', 'wss:'].includes(ws.protocol) &&
      [http, ws].every((url) => !url.username && !url.password && !url.search && !url.hash)
    );
  } catch {
    return false;
  }
}

export function failedConnection(error: unknown): 'unsupported' | 'unreachable' {
  return error instanceof SandboxWsError && ['unknown_tool', 'unsupported'].includes(error.code)
    ? 'unsupported'
    : 'unreachable';
}

function readProviders(value: unknown): ProviderPresence[] | undefined {
  if (typeof value !== 'object' || value === null || !('providers' in value) || !Array.isArray(value.providers)) {
    return undefined;
  }
  if (value.providers.length > providerKindSchema.options.length) return undefined;
  const providers: ProviderPresence[] = [];
  const seen = new Set<ProviderKind>();
  for (const provider of value.providers) {
    if (typeof provider !== 'object' || provider === null || !('kind' in provider) || !('live_workers' in provider)) {
      return undefined;
    }
    const kind = providerKindSchema.safeParse(provider.kind);
    const liveWorkers: unknown = provider.live_workers;
    if (!kind.success || typeof liveWorkers !== 'number' || !Number.isSafeInteger(liveWorkers) || liveWorkers < 0) {
      return undefined;
    }
    if (seen.has(kind.data)) return undefined;
    seen.add(kind.data);
    providers.push({ kind: kind.data, live_workers: liveWorkers });
  }
  return providers;
}

async function readStatus(global: GlobalOptions): Promise<ServiceStatus> {
  if (!validConnection(global)) return failedStatus('configuration-error');
  let client: SandboxWsClient | undefined;
  try {
    ({ client } = await connectClient(global));
    const providers = readProviders(await client.listCapabilities());
    return providers === undefined ? failedStatus('unsupported') : { version: 1, connection: 'connected', providers };
  } catch (error) {
    return failedStatus(failedConnection(error));
  } finally {
    client?.close();
  }
}

export function registerStatusCommand(program: Command): void {
  program
    .command('status')
    .description('Check gateway connectivity and worker heartbeats without creating resources')
    .action(async (_opts: unknown, command: Command) => {
      const global = command.optsWithGlobals() as GlobalOptions;
      const status = await readStatus(global).catch(() => failedStatus('unreachable'));
      if (global.json) {
        printJson(status);
      } else {
        process.stdout.write(`Gateway: ${status.connection}\n`);
        if (status.connection === 'connected') {
          printTable(
            ['PROVIDER', 'LIVE WORKERS'],
            status.providers.map(({ kind, live_workers }) => [kind, String(live_workers)]),
          );
        }
      }
      if (status.connection !== 'connected') process.exitCode = 1;
    });
}
