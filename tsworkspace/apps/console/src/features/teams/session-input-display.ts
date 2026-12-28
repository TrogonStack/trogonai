import { Code } from '@connectrpc/connect';
import { useCallback, useSyncExternalStore } from 'react';

import { type SessionInputChoice, type SessionInputDecision, type SessionInputState } from './session-input-client';

const maxTimer = 2_147_483_647;

export const sessionInputQuestion = 'Which review should run next?';

export const sessionInputDecisionLabels = {
  correctness: 'Correctness',
  security: 'Security',
  performance: 'Performance',
  decline: 'Decline',
} as const satisfies Record<SessionInputDecision, string>;

export const sessionInputChoiceLabels = {
  correctness: 'Correctness',
  security: 'Security',
  performance: 'Performance',
} as const satisfies Record<SessionInputChoice, string>;

export const sessionInputStateLabels = {
  pending: 'Pending',
  answered: 'Answered',
  declined: 'Declined',
  expired: 'Expired',
  withdrawn: 'Withdrawn',
} as const satisfies Record<SessionInputState, string>;

export function sessionInputFailure(code: Code) {
  switch (code) {
    case Code.PermissionDenied:
      return 'You do not have access to this review choice.';
    case Code.NotFound:
      return 'No review choice request found for this handoff.';
    case Code.InvalidArgument:
      return 'Check the selected handoff and try again.';
    case Code.FailedPrecondition:
    case Code.Aborted:
      return 'This review choice changed. Load it again before answering.';
    case Code.DataLoss:
      return 'The review choice response could not be verified.';
    default:
      return 'Review choice is unavailable. Try again.';
  }
}

export function formatSessionInputExpiry(expiresAtMs: bigint): string {
  if (expiresAtMs > BigInt(Number.MAX_SAFE_INTEGER)) return `${expiresAtMs.toString()} ms UTC`;
  const date = new Date(Number(expiresAtMs));
  if (Number.isNaN(date.getTime())) return `${expiresAtMs.toString()} ms UTC`;
  return date.toISOString();
}

export function sessionInputExpired(expiresAtMs: bigint, nowMs: number): boolean {
  return BigInt(nowMs) >= expiresAtMs;
}

export function useSessionInputExpired(expiresAtMs: bigint | undefined) {
  const subscribe = useCallback(
    (notify: () => void) => {
      if (expiresAtMs === undefined) return () => {};
      let timer: ReturnType<typeof setTimeout> | undefined;
      function check() {
        clearTimeout(timer);
        const remaining = Number(expiresAtMs) - Date.now();
        if (remaining > 0) timer = setTimeout(check, Math.min(maxTimer, remaining));
        notify();
      }
      check();
      window.addEventListener('focus', check);
      return () => {
        clearTimeout(timer);
        window.removeEventListener('focus', check);
      };
    },
    [expiresAtMs],
  );
  return useSyncExternalStore(
    subscribe,
    () => expiresAtMs !== undefined && sessionInputExpired(expiresAtMs, Date.now()),
    () => true,
  );
}
