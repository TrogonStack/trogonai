import { rpcCode, type BridgeError } from '@/lib/service-bridge';

/**
 * A command or query the scheduler refused, or a failure to reach it. `reason`
 * is the scheduler's reason code or a bridge code, never a value from a request.
 */
export class SchedulerServiceError extends Error {
  readonly kind = 'service' as const;

  constructor(
    readonly reason: string,
    message: string,
  ) {
    super(message);
    this.name = 'SchedulerServiceError';
  }
}

export function isSignedOut(error: unknown): boolean {
  return error instanceof SchedulerServiceError && error.reason === 'SIGNED_OUT';
}

const messages: Readonly<Record<string, string>> = {
  SCHEDULE_ALREADY_EXISTS:
    'A schedule already uses this id. If an earlier attempt was not confirmed, it may have been created: check the list before you try again.',
  SCHEDULE_ALREADY_PAUSED: 'The schedule is already paused.',
  SCHEDULE_ALREADY_ACTIVE: 'The schedule is already running.',
  SCHEDULE_ALREADY_COMPLETED: 'The schedule has run its last occurrence, so it cannot be resumed.',
  SCHEDULE_DELETED: 'The schedule was removed. Its id cannot be used again.',
  SCHEDULE_NOT_FOUND: 'The schedule no longer exists.',
  SCHEDULE_REPLY_TOO_LARGE: 'You have more schedules than the scheduler can list in one reply.',
  STREAM_WRITE_CONFLICT: 'The schedule changed at the same time. Try again.',
  ADMISSION_LIMIT_REACHED: 'The scheduler is busy. Try again in a moment.',
  STORAGE_UNAVAILABLE: 'The scheduler could not reach its storage. Try again in a moment.',
  PRINCIPAL_UNAUTHORIZED:
    'The scheduler refused this for the signed-in person. You can change only your own schedules and deliver only to your own subjects.',
  PRINCIPAL_MISSING: 'The scheduler could not tell who is asking.',
};

/** Keeps the scheduler's reason code. The scheduler's own text shows where it names what is wrong. */
export function toSchedulerError({ code, reason, message }: BridgeError): SchedulerServiceError {
  const known = Object.hasOwn(messages, reason) ? messages[reason] : undefined;
  if (known) return new SchedulerServiceError(reason, known);
  if (code === rpcCode.invalidArgument && reason === 'COMMAND_REQUEST_MALFORMED') {
    return new SchedulerServiceError(reason, `The scheduler refused the definition: ${message}`);
  }
  return new SchedulerServiceError(reason, message || 'The scheduler refused the request.');
}
