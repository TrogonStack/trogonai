import type { RoleGrantRead } from './role-grant-client';
import { formatExpiry, useGrantExpired } from './role-grant-display';

function balance(used: bigint, limit: bigint) {
  if (limit === 0n) return used === 0n ? 'limit is zero' : `limit is zero · over ceiling by ${used}`;
  if (used > limit) return `over ceiling by ${used - limit}`;
  if (used === limit) return 'at ceiling';
  return `${limit - used} remaining`;
}

function LimitLine({ label, used, limit, detail }: { label: string; used: bigint; limit: bigint; detail?: string }) {
  // Convert only the bounded percentage for display. Keep the totals exact.
  const percent = used >= limit ? 100 : Number((100n * used) / limit);
  return (
    <li className="grid content-start gap-1.5">
      <span className="text-foreground font-medium">{label}</span>{' '}
      <span className="bg-muted h-1 overflow-hidden rounded-full" aria-hidden>
        <span
          className={used >= limit ? 'bg-danger block h-full' : 'bg-primary block h-full'}
          style={{ width: `${percent}%` }}
        />
      </span>{' '}
      <span className="wrap-anywhere tabular-nums">
        {used.toString()} of {limit.toString()}
        {detail && ` (${detail})`} ·{' '}
        <span className={used >= limit ? 'text-danger-ink font-medium' : undefined}>{balance(used, limit)}</span>
      </span>
    </li>
  );
}

export function TeamLimitsObservation({ grant }: { grant: RoleGrantRead }) {
  const { workUsage: usage, reservations } = grant;
  const expired = useGrantExpired(usage?.expiresAtMs);
  if (!usage || !reservations || expired) {
    return (
      <p role="status" aria-label="Shared Team limits" className="text-muted-foreground text-xs">
        {expired
          ? 'Team policy expired. Refresh the grant to check for renewal.'
          : 'Shared Team limits are unavailable right now.'}
      </p>
    );
  }
  return (
    <section aria-label="Shared Team limits" className="text-muted-foreground grid gap-3 rounded-md border p-3 text-xs">
      <p className="wrap-anywhere">
        <span className="text-foreground font-medium">Shared Team limits</span> · policy revision{' '}
        {usage.policyRevision.toString()} · expires {formatExpiry(usage.expiresAtMs)}
      </p>
      <ul className="grid gap-3 sm:grid-cols-2">
        <LimitLine label="Reserved units" used={usage.reservedUnits} limit={usage.unitLimit} />
        <LimitLine label="Concurrent claims" used={usage.activeClaims} limit={usage.claimLimit} />
        <LimitLine
          label="Cumulative"
          used={usage.completedUnits + usage.reservedUnits}
          limit={usage.cumulativeLimit}
          detail={`${usage.completedUnits} completed + ${usage.reservedUnits} reserved`}
        />
        <LimitLine
          label="Private delegations from this Agent"
          used={usage.outstandingDelegations}
          limit={usage.delegationLimit}
        />
        {usage.directMessages && (
          <LimitLine
            label="Direct messages from this Agent"
            used={usage.directMessages.outstanding}
            limit={usage.directMessages.limit}
          />
        )}
        {usage.activeHandoffs && (
          <LimitLine
            label="Active handoffs for this Agent"
            used={usage.activeHandoffs.active}
            limit={usage.activeHandoffs.limit}
          />
        )}
      </ul>
      <p className="wrap-anywhere">
        Observed as of {formatExpiry(reservations.observedAtMs)}. Provider charges are excluded.
        {usage.directMessages && ' Direct messages count until settlement. Managed replies are excluded.'}
        {usage.activeHandoffs &&
          ' Active handoffs are counted from the first automatic turn reservation until acknowledgment or retirement.'}
      </p>
    </section>
  );
}
