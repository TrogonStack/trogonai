import type { SchedulesClients } from '../client';
import { createHttpSchedulesClients } from './http-client';

export { createHttpSchedulesClients, HttpSchedulesClient } from './http-client';

/**
 * `service` talks to `t3code-scheduler` through the console's bridge; anything
 * else keeps the in-memory demo.
 */
export function selectSchedulesClients(mode: string | undefined, fake: SchedulesClients): SchedulesClients {
  return mode === 'service' ? createHttpSchedulesClients() : fake;
}
