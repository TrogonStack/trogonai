import { Code } from '@connectrpc/connect';
import { useCallback, useSyncExternalStore } from 'react';

import { type SessionToolPermissionDecision, type SessionToolPermissionState } from './session-tool-permission-client';

const maxTimer = 2_147_483_647;

export const sessionToolPermissionQuestion = 'Approve this tool operation once, or deny it?';

export const sessionToolPermissionDecisionLabels = {
  approve_once: 'Approve once',
  deny: 'Deny',
} as const satisfies Record<SessionToolPermissionDecision, string>;

export const sessionToolPermissionStateLabels = {
  pending: 'Pending',
  approved: 'Approved once',
  denied: 'Denied',
  expired: 'Expired',
  withdrawn: 'Withdrawn',
  consumed: 'Consumed',
} as const satisfies Record<SessionToolPermissionState, string>;

export function sessionToolPermissionFailure(code: Code) {
  switch (code) {
    case Code.PermissionDenied:
      return 'You do not have access to this tool permission request.';
    case Code.NotFound:
      return 'No tool permission request found for this handoff and operation.';
    case Code.InvalidArgument:
      return 'Check the handoff ID and operation ID, then try again.';
    case Code.FailedPrecondition:
    case Code.Aborted:
      return 'This tool permission request changed. Load it again before deciding.';
    case Code.DataLoss:
      return 'The tool permission response could not be verified.';
    default:
      return 'Tool permission is unavailable. Try again.';
  }
}

export function formatSessionToolPermissionExpiry(expiresAtMs: bigint): string {
  if (expiresAtMs > BigInt(Number.MAX_SAFE_INTEGER)) return `${expiresAtMs.toString()} ms UTC`;
  const date = new Date(Number(expiresAtMs));
  if (Number.isNaN(date.getTime())) return `${expiresAtMs.toString()} ms UTC`;
  return date.toISOString();
}

export function formatSha256Digest(bytes: Uint8Array): string {
  return Array.from(bytes, (byte) => byte.toString(16).padStart(2, '0')).join('');
}

export function sessionToolPermissionExpired(expiresAtMs: bigint, nowMs: number): boolean {
  return BigInt(nowMs) >= expiresAtMs;
}

export function useSessionToolPermissionExpired(expiresAtMs: bigint | undefined) {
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
    () => expiresAtMs !== undefined && sessionToolPermissionExpired(expiresAtMs, Date.now()),
    () => true,
  );
}
