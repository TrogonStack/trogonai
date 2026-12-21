import { z } from 'zod';

import { SandboxWsError } from './errors.ts';
import type { SandboxSpec } from './wire.ts';

const text = z.string().refine((value) => !value.includes('\0'));
const nonempty = text.refine((value) => value.trim().length > 0);
const labelKey = nonempty.refine((key) => !key.includes('=') && key !== 'trogon-attempt');
const labels = z.record(labelKey, text);
const quantity = z.number().int().positive().max(0xffff_ffff);

/** Tenant-facing options. Only the worker resolves a profile into host resources. */
export const virtaxNativeOptionsSchema = z.strictObject({
  profile: nonempty.optional(),
  command: z
    .array(text)
    .refine(([program]) => program === undefined || program.trim().length > 0)
    .optional(),
  args: z.array(text).optional(),
  stop_signal: nonempty.optional(),
  when_it_ends: z.enum(['stop', 'restart', 'restart-on-failure']).optional(),
  name: nonempty.optional(),
  labels: labels.optional(),
  tags: z.array(nonempty).optional(),
  most_cpus: quantity.optional(),
  most_memory_mib: quantity.optional(),
  disk_name: nonempty.optional(),
  disk_labels: labels.optional(),
  disk_tags: z.array(nonempty).optional(),
});

export type VirtaxNativeOptions = z.infer<typeof virtaxNativeOptionsSchema>;

export function parseVirtaxNativeOptions(value: unknown): VirtaxNativeOptions {
  const result = virtaxNativeOptionsSchema.safeParse(value);
  if (!result.success) {
    const field = result.error.issues[0].path[0];
    const location = field === undefined ? 'native.virtax' : `native.virtax.${String(field)}`;
    throw new SandboxWsError('invalid_request', `invalid or unknown option in ${location}`);
  }
  return result.data;
}

export function validateVirtaxSpec(spec: SandboxSpec, options?: VirtaxNativeOptions): void {
  const cpu = spec.vcpu_millis;
  if (cpu !== undefined && (cpu <= 0 || cpu % 1000 !== 0 || cpu > 0xffff_ffff)) {
    throw new SandboxWsError('invalid_request', 'Virtax requires whole vCPUs');
  }
  if (cpu !== undefined && options?.most_cpus !== undefined && options.most_cpus < cpu / 1000) {
    throw new SandboxWsError('invalid_request', 'native.virtax.most_cpus must cover the boot CPU count');
  }
  if (!quantity.safeParse(spec.memory_mib).success) {
    throw new SandboxWsError('invalid_request', 'Virtax requires a positive whole number of MiB');
  }
  if (options?.most_memory_mib !== undefined) {
    const growth = options.most_memory_mib - spec.memory_mib;
    if (growth < 0 || growth % 128 !== 0) {
      throw new SandboxWsError(
        'invalid_request',
        'native.virtax.most_memory_mib must equal boot memory plus a multiple of 128 MiB',
      );
    }
  }
  if (spec.network_policy !== 'deny_all' && !(spec.network_policy === 'allow_all' && options?.profile)) {
    throw new SandboxWsError('invalid_request', 'Virtax requires deny-all unless using an approved network profile');
  }
}
