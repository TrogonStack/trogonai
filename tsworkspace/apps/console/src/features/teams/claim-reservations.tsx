import type { ClaimReservationsObservation } from './role-grant-client';
import { formatExpiry } from './role-grant-display';

function reservationHeadroom(capacity: bigint, reserved: bigint): { remaining: bigint } | { overCapacity: bigint } {
  if (reserved > capacity) return { overCapacity: reserved - capacity };
  return { remaining: capacity - reserved };
}

/**
 * Point-in-time reserved units against grant capacity. Absent means the host
 * could not observe; an explicit zero reserved is kept and is distinct.
 */
export function ReservationObservation({
  capacity,
  reservations,
}: {
  capacity: bigint;
  reservations: ClaimReservationsObservation | undefined;
}) {
  if (!reservations) {
    return (
      <p role="status" aria-label="Active claim reservations" className="text-muted-foreground text-xs">
        Claim reservations are unavailable right now.
      </p>
    );
  }
  const reserved = reservations.reservedClaimBudget;
  const headroom = reservationHeadroom(capacity, reserved);
  const balance =
    'remaining' in headroom
      ? `${headroom.remaining.toString()} remaining`
      : `over capacity by ${headroom.overCapacity.toString()}`;
  return (
    <p role="status" aria-label="Active claim reservations" className="text-muted-foreground text-xs">
      {reserved.toString()} of {capacity.toString()} units reserved · {balance} · as of{' '}
      {formatExpiry(reservations.observedAtMs)}
    </p>
  );
}

/**
 * Warns when a proposed capacity is below observed reserved units.
 */
export function ReductionReservationWarning({
  proposedCapacity,
  reservations,
}: {
  proposedCapacity: bigint;
  reservations: ClaimReservationsObservation;
}) {
  const overBy = reservations.reservedClaimBudget - proposedCapacity;
  if (overBy <= 0n) return null;
  return (
    <p role="status" aria-label="Reduction over capacity">
      {reservations.reservedClaimBudget.toString()} units are already reserved. This exceeds the proposed capacity of{' '}
      {proposedCapacity.toString()} by {overBy.toString()} as of {formatExpiry(reservations.observedAtMs)}. New claims
      may be blocked.
    </p>
  );
}
