import { exposedPortsSchema, type CreateSandboxOptions } from '@trogonai/sandbox-ws-client';

export function parsePorts(flags: string[]): CreateSandboxOptions['ports'] {
  return flags.length === 0 ? undefined : exposedPortsSchema.parse(flags.map(Number));
}
