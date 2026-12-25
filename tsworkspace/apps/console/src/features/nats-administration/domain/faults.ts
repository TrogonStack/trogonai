export type NatsAdministrationFaultReason = 'UNAUTHENTICATED' | 'FORBIDDEN' | 'UNAVAILABLE' | 'INVALID_RESPONSE';

const messages: Record<NatsAdministrationFaultReason, string> = {
  UNAUTHENTICATED: 'Sign in to the Console before reading NATS inventory.',
  FORBIDDEN: 'This Console principal is not allowed to read NATS inventory.',
  UNAVAILABLE: 'NATS inventory is unavailable. Try again later.',
  INVALID_RESPONSE: 'NATS inventory returned an invalid response.',
};

export class NatsAdministrationFault extends Error {
  readonly kind = 'authorization' as const;

  constructor(readonly reason: NatsAdministrationFaultReason) {
    super(messages[reason]);
    this.name = 'NatsAdministrationFault';
  }
}

export function isNatsAdministrationFault(error: unknown): error is NatsAdministrationFault {
  return error instanceof NatsAdministrationFault;
}
