import { act, renderHook } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';

import type { AgentPresence } from './activity-client';
import { useLivePresence } from './use-live-presence';

const maxTimer = 2_147_483_647;

function presence(overrides: Partial<AgentPresence> = {}): AgentPresence {
  return {
    agentId: 'agent:sol',
    agentRevision: 9007199254740993n,
    availability: 'ready',
    condition: '',
    deliveryCapability: 'on_user_prompt',
    expiresAtMs: BigInt(Date.now() + 60_000),
    ...overrides,
  };
}

afterEach(() => {
  vi.useRealTimers();
  vi.restoreAllMocks();
});

it('clears live fields when the lease expires locally without a network refresh', async () => {
  vi.useFakeTimers();
  const expiresAtMs = BigInt(Date.now() + 2_000);
  const agents = [
    presence({
      availability: 'blocked',
      condition: 'input',
      deliveryCapability: 'autonomous_idle_wake',
      expiresAtMs,
    }),
  ];
  const { result } = renderHook(() => useLivePresence(agents));
  expect(result.current[0]?.live.availability).toBe('blocked');
  expect(result.current[0]?.live.condition).toBe('input');
  expect(result.current[0]?.live.deliveryCapability).toBe('autonomous_idle_wake');

  await act(async () => {
    await vi.advanceTimersByTimeAsync(1_999);
  });
  expect(result.current[0]?.live.availability).toBe('blocked');

  await act(async () => {
    await vi.advanceTimersByTimeAsync(1);
  });
  expect(result.current[0]?.live).toEqual({
    availability: 'offline',
    condition: '',
    deliveryCapability: '',
  });
});

it('marks already-expired props offline on the next render', () => {
  vi.useFakeTimers();
  const { result, rerender } = renderHook(({ agents }) => useLivePresence(agents), {
    initialProps: {
      agents: [presence({ expiresAtMs: BigInt(Date.now() + 30_000) })],
    },
  });
  expect(result.current[0]?.live.availability).toBe('ready');

  rerender({
    agents: [
      presence({
        availability: 'busy',
        condition: 'failed',
        deliveryCapability: 'autonomous_idle_wake',
        expiresAtMs: BigInt(Date.now() - 1),
      }),
    ],
  });
  expect(result.current[0]?.live).toEqual({
    availability: 'offline',
    condition: '',
    deliveryCapability: '',
  });
});

it('keeps expired presence offline when the wall clock jumps backwards', async () => {
  vi.useFakeTimers();
  const start = Date.now();
  const expiresAtMs = BigInt(start + 1_000);
  const agents = [
    presence({
      availability: 'ready',
      deliveryCapability: 'on_user_prompt',
      expiresAtMs,
    }),
  ];
  const { result, rerender } = renderHook(() => useLivePresence(agents));

  await act(async () => {
    await vi.advanceTimersByTimeAsync(1_000);
  });
  expect(result.current[0]?.live.availability).toBe('offline');

  await act(async () => {
    vi.setSystemTime(start);
  });
  rerender();
  expect(result.current[0]?.live).toEqual({
    availability: 'offline',
    condition: '',
    deliveryCapability: '',
  });
});

it('clears the expiry timer on unmount and avoids intervals for long leases', () => {
  vi.useFakeTimers();
  const setTimeoutSpy = vi.spyOn(globalThis, 'setTimeout');
  const clearTimeoutSpy = vi.spyOn(globalThis, 'clearTimeout');
  const setIntervalSpy = vi.spyOn(globalThis, 'setInterval');
  const duration = 30 * 24 * 60 * 60 * 1000;
  const { unmount } = renderHook(() =>
    useLivePresence([
      presence({
        expiresAtMs: BigInt(Date.now() + duration),
      }),
    ]),
  );
  expect(setIntervalSpy).not.toHaveBeenCalled();
  const delay = setTimeoutSpy.mock.calls.map((call) => call[1]).find((value) => typeof value === 'number');
  expect(delay).toBe(maxTimer);

  unmount();
  expect(clearTimeoutSpy).toHaveBeenCalled();
});

it('does not re-arm a timer after the last live lease expires', async () => {
  vi.useFakeTimers();
  const setTimeoutSpy = vi.spyOn(globalThis, 'setTimeout');
  const agents = [presence({ expiresAtMs: BigInt(Date.now() + 500) })];
  const { result } = renderHook(() => useLivePresence(agents));
  const before = setTimeoutSpy.mock.calls.length;

  await act(async () => {
    await vi.advanceTimersByTimeAsync(500);
  });
  expect(result.current[0]?.live.availability).toBe('offline');
  const afterExpiry = setTimeoutSpy.mock.calls.length;
  expect(afterExpiry).toBe(before);

  await act(async () => {
    await vi.advanceTimersByTimeAsync(5_000);
  });
  expect(setTimeoutSpy.mock.calls.length).toBe(afterExpiry);
});
