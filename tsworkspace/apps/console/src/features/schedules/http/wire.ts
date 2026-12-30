import type { BridgeIdentitySource } from '@/lib/service-bridge';

/* What the browser and the console's scheduler bridge agree on, beyond what every service bridge shares. */

export const schedulerBridgePath = '/__console/scheduler';

/** Who the bridge acts as, and what that person may name in a schedule. */
export interface SchedulerIdentity {
  readonly principalId: string;
  readonly source: BridgeIdentitySource;
  /** The first eight bytes, as 16 lowercase hex digits, of every schedule id this person owns. */
  readonly scheduleIdPrefix: string;
  /** The scheduler delivers only to this prefix followed by one task token. It ends in a dot. */
  readonly deliveryPrefix: string;
}

export function parseSchedulerIdentity(value: unknown): SchedulerIdentity | undefined {
  if (typeof value !== 'object' || value === null) return undefined;
  const { principalId, source, scheduleIdPrefix, deliveryPrefix } = value as Record<string, unknown>;
  if (typeof principalId !== 'string') return undefined;
  if (source !== 'session' && source !== 'operator' && source !== 'local-override') return undefined;
  if (typeof scheduleIdPrefix !== 'string' || !/^[0-9a-f]{16}$/.test(scheduleIdPrefix)) return undefined;
  if (typeof deliveryPrefix !== 'string' || !deliveryPrefix.endsWith('.')) return undefined;
  return { principalId, source, scheduleIdPrefix, deliveryPrefix };
}
