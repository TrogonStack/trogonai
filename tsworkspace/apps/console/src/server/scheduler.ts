import { createHash } from 'node:crypto';

import { create, fromBinary, toBinary } from '@bufbuild/protobuf';
import { AnySchema } from '@bufbuild/protobuf/wkt';
import {
  CreateScheduleSchema,
  DecideRequestSchema,
  DecideResponseSchema,
  GetScheduleRequestSchema,
  GetScheduleResponseSchema,
  ListSchedulesRequestSchema,
  ListSchedulesResponseSchema,
  PauseScheduleSchema,
  RemoveScheduleSchema,
  ResumeScheduleSchema,
  type DecideRequest,
} from '@trogonai/proto';

import { schedulerBridgePath, type SchedulerIdentity } from '../features/schedules/http/wire';
import { rpcCode } from '../lib/service-bridge';
import {
  BridgeFailure,
  bridgeRoute,
  serviceBridge,
  serviceBridgeConfigFromEnv,
  type BridgeHost,
  type ServiceBridge,
  type ServiceBridgeConfig,
  type ServiceRequest,
  type SessionLookup,
  type SignedInPerson,
} from './service-bridge';

/*
 * Relays the console's schedule calls to `t3code-scheduler` over NATS
 * request/reply. The shared bridge names the caller. The scheduler accepts only
 * schedule ids and delivery subjects derived from that caller, so `/identity`
 * tells the browser both prefixes.
 */

const SUBJECT_PREFIX = 't3code.scheduler.v1';
const DELIVERY_PREFIX = 't3code.due.v1';
/** Half of the NATS default payload limit, which also has to hold the headers and the recorded event. */
const MAX_BODY_BYTES = 512 * 1024;
const TYPE_URL_PREFIX = 'type.googleapis.com/';

const allowedCommands = new Map(
  [CreateScheduleSchema, PauseScheduleSchema, ResumeScheduleSchema, RemoveScheduleSchema].map((schema) => [
    TYPE_URL_PREFIX + schema.typeName,
    schema,
  ]),
);

/** Reads the bridge's configuration. Returns nothing while the NATS URL is unset, which leaves the bridge off. */
export function schedulerConfigFromEnv(env: NodeJS.ProcessEnv): ServiceBridgeConfig | undefined {
  return serviceBridgeConfigFromEnv(env, 'TROGONAI_SCHEDULER');
}

/** The scheduler's `ScheduleOwner`: the first eight bytes of SHA-256 over `kind:id`, as 16 hex digits. */
export function scheduleOwnerPrefix(principal: string): string {
  return createHash('sha256').update(principal, 'utf8').digest('hex').slice(0, 16);
}

/** Lets through only the schedule commands, each reduced to the fields this console knows. */
function admitCommand(request: DecideRequest): DecideRequest {
  const command = request.command;
  const schema = command && allowedCommands.get(command.typeUrl);
  if (!schema) {
    throw new BridgeFailure({
      code: rpcCode.invalidArgument,
      reason: 'COMMAND_NOT_ALLOWED',
      message: 'The console can only create, pause, resume or remove a schedule.',
    });
  }
  let value: Uint8Array;
  try {
    value = toBinary(schema, fromBinary(schema, command.value, { readUnknownFields: false }));
  } catch {
    throw new BridgeFailure({
      code: rpcCode.invalidArgument,
      reason: 'COMMAND_INVALID',
      message: 'The request is not a valid schedule command.',
    });
  }
  return { ...request, command: create(AnySchema, { typeUrl: command.typeUrl, value }) };
}

const subjectFor = (method: string) => (person: SignedInPerson) =>
  `${SUBJECT_PREFIX}.person.${person.subject}.${method}`;

/** Connect-style middleware for `/__console/scheduler`. */
export function schedulerBridge(
  config: ServiceBridgeConfig | undefined,
  service?: ServiceRequest,
  lookup?: SessionLookup,
  host?: BridgeHost,
): ServiceBridge {
  return serviceBridge({
    path: schedulerBridgePath,
    config,
    connectionName: 'trogonai-console-scheduler',
    maxBodyBytes: MAX_BODY_BYTES,
    wording: {
      service: 'The scheduler',
      signedOut: 'Sign in to the Console to see and manage your schedules.',
      unconfigured: 'The scheduler is not configured. Set TROGONAI_SCHEDULER_NATS_URL and restart the Console server.',
      invalidRequest: 'The request is not a valid scheduler message.',
    },
    identity: ({ principalId, subject, source }): SchedulerIdentity => ({
      principalId,
      source,
      scheduleIdPrefix: scheduleOwnerPrefix(`person:${subject}`),
      deliveryPrefix: `${DELIVERY_PREFIX}.person.${subject}.`,
    }),
    routes: {
      '/decide': bridgeRoute({
        subject: subjectFor('DeciderService.Decide'),
        input: DecideRequestSchema,
        output: DecideResponseSchema,
        admit: admitCommand,
      }),
      '/get': bridgeRoute({
        subject: subjectFor('ScheduleQueryService.GetSchedule'),
        input: GetScheduleRequestSchema,
        output: GetScheduleResponseSchema,
      }),
      '/list': bridgeRoute({
        subject: subjectFor('ScheduleQueryService.ListSchedules'),
        input: ListSchedulesRequestSchema,
        output: ListSchedulesResponseSchema,
      }),
    },
    service,
    lookup,
    host,
  });
}
