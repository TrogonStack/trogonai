import { accessSync, constants } from 'node:fs';

import type { DashboardFeature } from '../lib/dashboard-features.ts';
import { rpcCode, type BridgeError } from '../lib/service-bridge.ts';
import { headerValues, type ConsoleRequest } from './console-http.ts';
import type { checkSession } from './console-sign-in.ts';
import type { BridgeGuard, ServiceBridge } from './service-bridge.ts';

/*
 * Hosts the scheduler bridge in the signed-in Compose Console. That Console
 * admits one operator, so configuration can name the principal, provided every
 * request first proves that the operator is signed in. No other Console mode
 * can make that promise.
 */

export const schedulerPath = '/__console/scheduler';
const natsUrl = 'TROGONAI_SCHEDULER_NATS_URL';
const principal = 'TROGONAI_SCHEDULER_PRINCIPAL_ID';
const sessionUrl = 'TROGONAI_SCHEDULER_SESSION_URL';
const credentials = 'TROGONAI_SCHEDULER_NATS_CREDS';

/** Its message names settings, never their values, so it is safe to print. */
export class SchedulerSetupError extends Error {}

/** The host supplies the guard, so a bridge cannot exist without one. */
export type HostedScheduler = (guard: BridgeGuard) => ServiceBridge;

const isSet = (env: NodeJS.ProcessEnv, name: string) => !!env[name]?.trim();

export function refuseScheduler(env: NodeJS.ProcessEnv) {
  if (isSet(env, natsUrl))
    throw new SchedulerSetupError(
      `${natsUrl} works only in the Compose Console, which admits a single operator. Unset it to start this Console.`,
    );
}

/** The bundle that `pnpm build` writes. A Console without a scheduler never loads it. */
const loadBundle = (): Promise<typeof import('./scheduler.ts')> =>
  import(new URL('../../dist-server/scheduler.js', import.meta.url).href);

/** Reads the settings of the Compose Console. Returns nothing while the scheduler is off. */
export async function hostedScheduler(
  env: NodeJS.ProcessEnv,
  features: ReadonlySet<DashboardFeature>,
  load = loadBundle,
): Promise<HostedScheduler | undefined> {
  if (!isSet(env, natsUrl) || !features.has('sample-dashboard')) return undefined;
  if (isSet(env, sessionUrl))
    throw new SchedulerSetupError(
      `Unset ${sessionUrl}. This Console checks its own sign-in, and ${principal} names its operator.`,
    );
  if (!isSet(env, principal))
    throw new SchedulerSetupError(`Set ${principal} to the person that the Console operator is in the scheduler.`);
  const file = env[credentials]?.trim();
  if (file) {
    try {
      accessSync(file, constants.R_OK);
    } catch {
      throw new SchedulerSetupError(`The Console cannot read the file that ${credentials} names.`);
    }
  }
  const { schedulerBridge, schedulerConfigFromEnv } = await load().catch(() => {
    throw new SchedulerSetupError('The scheduler connection is not built. Run pnpm build in tsworkspace/apps/console.');
  });
  let config: ReturnType<typeof schedulerConfigFromEnv>;
  try {
    config = schedulerConfigFromEnv(env);
  } catch (error) {
    throw new SchedulerSetupError(error instanceof Error ? error.message : 'Invalid scheduler settings.');
  }
  return (guard) => schedulerBridge(config, undefined, undefined, { guard, principalSource: 'operator' });
}

const refusals: Record<401 | 403 | 503, BridgeError> = {
  401: {
    code: rpcCode.unauthenticated,
    reason: 'SIGNED_OUT',
    message: 'Sign in to the Console to see and manage your schedules.',
  },
  403: {
    code: rpcCode.permissionDenied,
    reason: 'NOT_THE_OPERATOR',
    message: 'Only the operator of this Console can see and manage its schedules.',
  },
  503: {
    code: rpcCode.unavailable,
    reason: 'SERVICE_UNAVAILABLE',
    message: 'The sign-in service could not be reached.',
  },
};

/**
 * Admits a request that this Console's own page sent while its operator is signed in. The Console has already checked
 * the peer address and the Host.
 */
export function operatorGuard(
  origin: string,
  session: (req: ConsoleRequest) => ReturnType<typeof checkSession>,
): BridgeGuard {
  return async (req) => {
    const origins = headerValues(req, 'origin');
    const site = req.headers['sec-fetch-site'];
    // Browsers leave Origin out of a same-origin GET, so only a GET may lack it.
    if (origins ? origins.length !== 1 || origins[0] !== origin : req.method !== 'GET') return false;
    if (site !== undefined && site !== 'same-origin') return false;
    const { status } = await session(req);
    return status === 204 || refusals[status];
  };
}

export const isSchedulerRequest = (path: string) => path === schedulerPath || path.startsWith(schedulerPath + '/');
