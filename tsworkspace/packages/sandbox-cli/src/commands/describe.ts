import {
  providerKindSchema,
  providerOfferingSchema,
  type ProviderKind,
  type ProviderOffering,
  type SandboxWsClient,
} from '@trogonai/sandbox-ws-client';
import { Command } from 'commander';

import { connectClient, type GlobalOptions } from '../context.js';
import { printJson, printTable } from '../output.js';
import { failedConnection, validConnection, type Connection } from './status.js';

type Offering = { provider: ProviderKind; live_workers: number } & ProviderOffering;
type Description = { version: 1; connection: Connection; offerings: Offering[] };

const MAX_OFFERINGS = 64;

function failedDescription(connection: Exclude<Connection, 'connected'>): Description {
  return { version: 1, connection, offerings: [] };
}

/** `undefined` when the response is malformed or comes from a gateway without offerings. */
function readOfferings(value: unknown): Offering[] | undefined {
  if (typeof value !== 'object' || value === null || !('providers' in value) || !Array.isArray(value.providers)) {
    return undefined;
  }
  const offerings: Offering[] = [];
  const seen = new Set<ProviderKind>();
  for (const entry of value.providers) {
    if (typeof entry !== 'object' || entry === null || !('kind' in entry) || !('offering' in entry)) {
      return undefined;
    }
    if (entry.offering === null) continue;
    // `sandbox create --provider` refuses a kind this CLI does not know, so it is not offered.
    const kind = providerKindSchema.safeParse(entry.kind);
    if (!kind.success) continue;
    const offering = providerOfferingSchema.safeParse(entry.offering);
    const liveWorkers: unknown = 'live_workers' in entry ? entry.live_workers : undefined;
    if (
      !offering.success ||
      typeof liveWorkers !== 'number' ||
      !Number.isSafeInteger(liveWorkers) ||
      liveWorkers < 1 ||
      seen.has(kind.data)
    ) {
      return undefined;
    }
    seen.add(kind.data);
    offerings.push({ provider: kind.data, live_workers: liveWorkers, ...offering.data });
  }
  return offerings.length > MAX_OFFERINGS ? undefined : offerings;
}

async function readDescription(global: GlobalOptions): Promise<Description> {
  if (!validConnection(global)) return failedDescription('configuration-error');
  let client: SandboxWsClient | undefined;
  try {
    ({ client } = await connectClient(global));
    const offerings = readOfferings(await client.listCapabilities());
    return offerings === undefined
      ? failedDescription('unsupported')
      : { version: 1, connection: 'connected', offerings };
  } catch (error) {
    return failedDescription(failedConnection(error));
  } finally {
    client?.close();
  }
}

function offeringRow(offering: Offering): string[] {
  const actions = Object.entries(offering.actions)
    .filter(([, supported]) => supported)
    .map(([action]) => action);
  const { deny_all: denyAll, enforcement } = offering.network;
  return [
    offering.provider,
    offering.display_name,
    String(offering.live_workers),
    offering.isolation_tier,
    offering.image.default ?? '-',
    `${denyAll ? 'deny-all' : 'open-only'} (${enforcement})`,
    String(offering.limits.max_lifetime_seconds ?? '-'),
    actions.join(',') || '-',
  ];
}

export function registerDescribeCommand(program: Command): void {
  program
    .command('describe')
    .description('Describe what the connected workers offer, without creating resources')
    .action(async (_opts: unknown, command: Command) => {
      const global = command.optsWithGlobals() as GlobalOptions;
      const description = await readDescription(global).catch(() => failedDescription('unreachable'));
      if (global.json) {
        printJson(description);
      } else {
        process.stdout.write(`Gateway: ${description.connection}\n`);
        if (description.connection === 'connected') {
          printTable(
            ['PROVIDER', 'NAME', 'WORKERS', 'ISOLATION', 'IMAGE', 'NETWORK', 'MAX SECONDS', 'ACTIONS'],
            description.offerings.map(offeringRow),
          );
        }
      }
      if (description.connection !== 'connected') process.exitCode = 1;
    });
}
