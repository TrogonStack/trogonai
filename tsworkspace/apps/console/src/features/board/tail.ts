import type { board } from '@trogonai/proto';
import { useEffect, useRef } from 'react';

import { useBoardClient } from './context';

const maxDeadline = 2_147_483_647;

export interface TailOptions {
  enabled: boolean;
  kinds: readonly string[];
  includeBookkeeping?: boolean;
  retryMs?: number;
  // The first event proves the stream is open. It runs before that event's `onEvent`.
  onOpen?: () => void;
  onEvent: (event: board.Event) => void;
  onReconnect?: () => void;
}

// Keeps one Tail stream open for a board and reopens it when it drops. Each screen decides what an event refreshes.
export function useTail(boardId: string, options: TailOptions) {
  const client = useBoardClient();
  const latest = useRef(options);
  latest.current = options;
  const { enabled, retryMs = 1000 } = options;
  useEffect(() => {
    if (!enabled) return;
    const controller = new AbortController();
    void (async () => {
      while (!controller.signal.aborted) {
        try {
          const { kinds, includeBookkeeping = false } = latest.current;
          const stream = client.tail(
            { boardId, filter: { kinds: [...kinds], includeBookkeeping } },
            { signal: controller.signal, timeoutMs: maxDeadline },
          );
          let opened = false;
          for await (const event of stream) {
            if (!opened) {
              opened = true;
              latest.current.onOpen?.();
            }
            latest.current.onEvent(event);
          }
        } catch {
          // Reopening the tail also refreshes changes missed while disconnected.
        }
        if (controller.signal.aborted) return;
        await new Promise((resolve) => setTimeout(resolve, retryMs));
        if (!controller.signal.aborted) latest.current.onReconnect?.();
      }
    })();
    return () => controller.abort();
  }, [boardId, client, enabled, retryMs]);
}
