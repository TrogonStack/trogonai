import { useEffect, useState } from 'react';

import { cn } from '@/lib/utils';

const maxTimer = 2_147_483_647;

function leaseExpired(claimExpiresAtMs: bigint, nowMs: number): boolean {
  return BigInt(nowMs) >= claimExpiresAtMs;
}

function formatExpiresAt(claimExpiresAtMs: bigint): string {
  const at = Number(claimExpiresAtMs);
  return new Date(at).toISOString();
}

/**
 * Observed claim budget and lease for Console work details. Local expiry
 * clears the reservation display even when refresh hangs. The host decides eligibility.
 */
export function WorkClaimLease({ claimBudget, claimExpiresAtMs }: { claimBudget: bigint; claimExpiresAtMs: bigint }) {
  const [nowMs, setNowMs] = useState(() => Date.now());
  const expired = leaseExpired(claimExpiresAtMs, nowMs);
  const deadline = expired ? undefined : Number(claimExpiresAtMs);

  useEffect(() => {
    if (deadline === undefined) return;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const arm = () => {
      const remaining = deadline - Date.now();
      if (remaining <= 0) {
        setNowMs(Date.now());
        return;
      }
      if (remaining > maxTimer) {
        timer = setTimeout(arm, maxTimer);
        return;
      }
      timer = setTimeout(arm, remaining);
    };
    arm();
    return () => {
      if (timer !== undefined) clearTimeout(timer);
    };
  }, [deadline]);

  return (
    <>
      <div className="flex flex-col gap-1">
        <dt className="micro text-muted-foreground">Claim budget</dt>
        <dd className="font-mono text-sm wrap-anywhere">
          <bdi>{claimBudget.toString()}</bdi>
        </dd>
      </div>
      <div className="flex flex-col gap-1">
        <dt className="micro text-muted-foreground">Reservation</dt>
        <dd className={cn('font-mono text-sm wrap-anywhere', expired && 'text-danger-ink')}>
          {expired ? 'Observed lease expired. Refresh to check for renewal.' : 'Reserved against Agent capacity'}
        </dd>
      </div>
      <div className="flex flex-col gap-1">
        <dt className={cn('micro', expired ? 'text-danger-ink' : 'text-muted-foreground')}>
          {expired ? 'Lease expired' : 'Lease expires'}
        </dt>
        <dd className={cn('font-mono text-sm wrap-anywhere', expired && 'text-danger-ink')}>
          <bdi>{formatExpiresAt(claimExpiresAtMs)}</bdi>
        </dd>
      </div>
    </>
  );
}
