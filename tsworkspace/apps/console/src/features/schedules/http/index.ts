import { hostsScheduler } from '@/lib/console-mode';

import type { SchedulesClients } from '../client';
import { createHttpSchedulesClients } from './http-client';

export { createHttpSchedulesClients, HttpSchedulesClient } from './http-client';

/**
 * Talks to `t3code-scheduler` through the console's bridge when the server says
 * it hosts one, or when a Vite build asks for `service`. Anything else keeps the
 * in-memory demo.
 */
export function selectSchedulesClients(mode: string | undefined, fake: SchedulesClients): SchedulesClients {
  return mode === 'service' || hostsScheduler() ? createHttpSchedulesClients() : fake;
}
