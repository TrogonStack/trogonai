import { useSyncExternalStore } from 'react';

// When Board answered by its own clock, and when that answer arrived by the viewer's.
export interface ServerClock {
  readonly asOfMs: number;
  readonly receivedAtMs: number;
}

// The two clocks are never compared: only the local time passed since the answer is added to the server's time.
export function serverNow(clock: ServerClock, localNowMs: number): number {
  return clock.asOfMs + Math.max(0, localNowMs - clock.receivedAtMs);
}

export function localMidnight(nowMs: number): number {
  return new Date(nowMs).setHours(0, 0, 0, 0);
}

const listeners = new Set<() => void>();
let timer: ReturnType<typeof setInterval> | undefined;

function tick() {
  for (const listener of listeners) listener();
}

function subscribe(listener: () => void) {
  if (listeners.size === 0) {
    timer = setInterval(tick, 1000);
    // Browsers slow timers in hidden tabs, so catch up as soon as the tab shows again.
    document.addEventListener('visibilitychange', tick);
  }
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
    if (listeners.size > 0) return;
    clearInterval(timer);
    document.removeEventListener('visibilitychange', tick);
  };
}

export function useLocalNow(): number {
  return useSyncExternalStore(subscribe, () => Math.floor(Date.now() / 1000)) * 1000;
}

// Renders again only when the viewer's day changes.
export function useLocalMidnight(): number {
  return useSyncExternalStore(subscribe, () => localMidnight(Date.now()));
}
