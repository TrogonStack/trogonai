import { Code } from '@connectrpc/connect';
import { useCallback, useSyncExternalStore } from 'react';

const maxTimer = 2_147_483_647;

export function grantFailure(code: Code) {
  switch (code) {
    case Code.PermissionDenied:
      return 'You do not have access to role grants for this team.';
    case Code.NotFound:
      return 'No role grant found for that Agent revision.';
    case Code.InvalidArgument:
      return 'Check the selected Agent revision and grant terms.';
    case Code.FailedPrecondition:
    case Code.Aborted:
      return 'This role grant changed. Load it again before trying again.';
    case Code.DataLoss:
      return 'The role grant response could not be verified.';
    default:
      return 'Role grants are unavailable. Try again.';
  }
}

export function formatExpiry(expiresAtMs: bigint): string {
  if (expiresAtMs > BigInt(Number.MAX_SAFE_INTEGER)) return `${expiresAtMs.toString()} ms UTC`;
  const date = new Date(Number(expiresAtMs));
  if (Number.isNaN(date.getTime())) return `${expiresAtMs.toString()} ms UTC`;
  return date.toISOString();
}

export function grantExpired(expiresAtMs: bigint, nowMs: number): boolean {
  return BigInt(nowMs) >= expiresAtMs;
}

// Check the wall clock on the first render too. A grant can expire while its read is in flight.
export function useGrantExpired(expiresAtMs: bigint | undefined) {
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
    () => expiresAtMs !== undefined && grantExpired(expiresAtMs, Date.now()),
    () => true,
  );
}
