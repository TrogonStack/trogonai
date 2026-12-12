import { leaseId } from '@trogonai/sandbox-ws-client';
import { Command } from 'commander';

import { connectClient, type GlobalOptions } from '../context.js';
import { printJson } from '../output.js';

export function registerUsageCommands(program: Command): void {
  program
    .command('usage [lease-id]')
    .description('Print tenant live usage or a lease usage report as JSON')
    .action(async (id: string | undefined, _opts: unknown, command: Command) => {
      const parsed = id === undefined ? undefined : leaseId(id);
      const { client } = await connectClient(command.optsWithGlobals() as GlobalOptions);
      try {
        printJson(parsed === undefined ? await client.tenantUsage() : await client.leaseUsage(parsed));
      } finally {
        client.close();
      }
    });
  program
    .command('limits')
    .description('Print tenant capacity and request limits as JSON')
    .action(async (_opts: unknown, command: Command) => {
      const { client } = await connectClient(command.optsWithGlobals() as GlobalOptions);
      try {
        printJson(await client.limits());
      } finally {
        client.close();
      }
    });
}
