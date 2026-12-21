import { leaseId, type SuspendRequestLevel } from '@trogonai/sandbox-ws-client';
import { Command, Option } from 'commander';

import { connectClient, type GlobalOptions } from '../context.js';
import { isoFromWireSystemTime, printJson } from '../output.js';

interface LifecycleOptions {
  maxSeconds?: string;
  level?: SuspendRequestLevel;
}

const descriptions = {
  pause: 'Pause a lease in place until resume',
  resume: 'Resume a paused lease',
  suspend: 'Suspend a lease until wake',
  wake: 'Wake a suspended lease',
} as const;

export function registerLifecycleCommands(program: Command): void {
  for (const verb of ['pause', 'resume', 'suspend', 'wake'] as const) {
    const action = program.command(`${verb} <lease-id>`).description(descriptions[verb]);
    if (verb === 'pause' || verb === 'suspend') {
      action.option('--max-seconds <n>', 'maximum time before the broker reaps the lease');
    }
    if (verb === 'suspend') {
      action.addOption(new Option('--level <level>', 'requested suspend level').choices(['auto', 'memory', 'disk']));
    }
    action.action(async (id: string, opts: LifecycleOptions, command: Command) => {
      const global = command.optsWithGlobals() as GlobalOptions;
      const seconds = opts.maxSeconds === undefined ? undefined : Number(opts.maxSeconds);
      if (seconds !== undefined && (!Number.isSafeInteger(seconds) || seconds <= 0 || seconds > 0xffff_ffff)) {
        throw new Error('--max-seconds requires a positive 32-bit integer');
      }
      const lease = leaseId(id);
      const { client } = await connectClient(global);
      try {
        const transition = () => {
          switch (verb) {
            case 'pause':
              return client.pauseLease(lease, seconds);
            case 'resume':
              return client.resumeLease(lease);
            case 'suspend':
              return client.suspendLease(lease, { level: opts.level, maxSuspendedSeconds: seconds });
            case 'wake':
              return client.wakeLease(lease);
          }
        };
        const result = await transition();
        if (result.outcome === 'unsupported') throw new Error(`${verb} is unsupported for lease ${id}`);
        if (global.json) return printJson(result);
        const level = 'level' in result ? ` (${result.level})` : '';
        const time =
          'reap_at' in result
            ? `reap at ${isoFromWireSystemTime(result.reap_at)}`
            : `deadline ${isoFromWireSystemTime(result.deadline)}`;
        process.stdout.write(`${result.outcome}${level}, ${time}\n`);
      } finally {
        client.close();
      }
    });
  }
}
