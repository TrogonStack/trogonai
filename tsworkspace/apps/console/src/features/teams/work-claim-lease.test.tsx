import { act, render, screen } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';

import { WorkClaimLease } from './work-claim-lease';

const maxTimer = 2_147_483_647;

afterEach(() => {
  vi.useRealTimers();
  vi.restoreAllMocks();
});

it('shows the exact claim budget as reserved against Agent capacity while the lease is active', () => {
  render(<WorkClaimLease claimBudget={9007199254740993n} claimExpiresAtMs={BigInt(Date.now() + 60_000)} />);
  expect(screen.getByText('9007199254740993')).toBeVisible();
  expect(screen.getByText('Reserved against Agent capacity')).toBeVisible();
  expect(screen.getByText('Lease expires')).toBeVisible();
  expect(screen.queryByText('Lease expired')).toBeNull();
  expect(screen.queryByText('Observed lease expired. Refresh to check for renewal.')).toBeNull();
});

it('releases the reservation display when the lease expires locally', async () => {
  vi.useFakeTimers();
  const expiresAtMs = BigInt(Date.now() + 5_000);
  render(<WorkClaimLease claimBudget={3n} claimExpiresAtMs={expiresAtMs} />);
  expect(screen.getByText('Reserved against Agent capacity')).toBeVisible();
  expect(screen.getByText('3')).toBeVisible();

  await act(async () => {
    await vi.advanceTimersByTimeAsync(4_999);
  });
  expect(screen.getByText('Reserved against Agent capacity')).toBeVisible();

  await act(async () => {
    await vi.advanceTimersByTimeAsync(1);
  });
  expect(screen.getByText('Observed lease expired. Refresh to check for renewal.')).toBeVisible();
  expect(screen.getByText('Observed lease expired. Refresh to check for renewal.')).toHaveClass('text-danger-ink');
  expect(screen.getByText('Lease expired')).toBeVisible();
  expect(screen.getByText('Lease expired')).toHaveClass('text-danger-ink');
  expect(screen.getByText('3')).toBeVisible();
  expect(screen.queryByText('Reserved against Agent capacity')).toBeNull();
});

it('restores an active reservation when the lease deadline renews', () => {
  vi.useFakeTimers();
  const first = BigInt(Date.now() + 1_000);
  const { rerender } = render(<WorkClaimLease claimBudget={3n} claimExpiresAtMs={first} />);
  expect(screen.getByText('Reserved against Agent capacity')).toBeVisible();

  rerender(<WorkClaimLease claimBudget={3n} claimExpiresAtMs={BigInt(Date.now() - 1)} />);
  expect(screen.getByText('Observed lease expired. Refresh to check for renewal.')).toBeVisible();

  rerender(<WorkClaimLease claimBudget={5n} claimExpiresAtMs={BigInt(Date.now() + 30_000)} />);
  expect(screen.getByText('5')).toBeVisible();
  expect(screen.getByText('Reserved against Agent capacity')).toBeVisible();
  expect(screen.getByText('Lease expires')).toBeVisible();
  expect(screen.queryByText('Observed lease expired. Refresh to check for renewal.')).toBeNull();
});

it('clears the expiry timer on unmount and avoids intervals for long leases', async () => {
  vi.useFakeTimers();
  const setTimeoutSpy = vi.spyOn(globalThis, 'setTimeout');
  const clearTimeoutSpy = vi.spyOn(globalThis, 'clearTimeout');
  const setIntervalSpy = vi.spyOn(globalThis, 'setInterval');
  const duration = 30 * 24 * 60 * 60 * 1000;
  const { unmount } = render(<WorkClaimLease claimBudget={1n} claimExpiresAtMs={BigInt(Date.now() + duration)} />);
  expect(setIntervalSpy).not.toHaveBeenCalled();
  const delay = setTimeoutSpy.mock.calls.map((call) => call[1]).find((value) => typeof value === 'number');
  expect(delay).toBe(maxTimer);

  unmount();
  expect(clearTimeoutSpy).toHaveBeenCalled();

  setTimeoutSpy.mockClear();
  clearTimeoutSpy.mockClear();
  const short = render(<WorkClaimLease claimBudget={1n} claimExpiresAtMs={BigInt(Date.now() + 1_000)} />);
  await act(async () => {
    await vi.advanceTimersByTimeAsync(1_000);
  });
  expect(screen.getByText('Observed lease expired. Refresh to check for renewal.')).toBeVisible();
  short.unmount();
  expect(clearTimeoutSpy).toHaveBeenCalled();
});
