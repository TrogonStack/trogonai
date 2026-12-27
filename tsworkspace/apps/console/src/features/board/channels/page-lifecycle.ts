import { useSyncExternalStore } from 'react';

// Whether the page sits in the back/forward cache. The old Board page released its terminal, live
// feeds and media previews on `pagehide`, and restored them when a cached page was shown again.
let hidden = false;
const listeners = new Set<() => void>();

function publish(next: boolean) {
  if (hidden === next) return;
  hidden = next;
  for (const listener of listeners) listener();
}

function subscribe(listener: () => void) {
  if (listeners.size === 0) {
    window.addEventListener('pagehide', onHide);
    window.addEventListener('pageshow', onShow);
  }
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
    if (listeners.size === 0) {
      window.removeEventListener('pagehide', onHide);
      window.removeEventListener('pageshow', onShow);
    }
  };
}

function onHide() {
  publish(true);
}

function onShow(event: PageTransitionEvent) {
  if (event.persisted) publish(false);
}

export function usePageHidden(): boolean {
  return useSyncExternalStore(
    subscribe,
    () => hidden,
    () => false,
  );
}

// Test support: a page that was never hidden.
export function resetPageLifecycle(): void {
  hidden = false;
}
