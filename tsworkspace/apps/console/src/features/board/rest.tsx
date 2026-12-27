import { createContext, useContext, type ReactNode } from 'react';

import { checkConflict, type BoardSessionEvents } from './client';

// Board routes that are not RPC methods: attachment bytes, Slack delivery records and worker checks. The page always
// POSTs under `/board/v1alpha1/boards/`, and the Console server maps each path to its Board route and attaches
// the credential, so page code never holds a bearer token and the same-origin check always applies.
export type BoardRest = (
  path: string,
  init?: { body?: Blob; headers?: Record<string, string>; signal?: AbortSignal },
) => Promise<Response>;

export function boardRestPath(boardId: string, ...parts: string[]): string {
  return ['/board/v1alpha1/boards', boardId, ...parts]
    .map((part, index) => (index ? encodeURIComponent(part) : part))
    .join('/');
}

export function createBoardRest(options: { sessionTag?: string } & BoardSessionEvents = {}): BoardRest {
  return async (path, init = {}) => {
    const headers = new Headers(init.headers);
    if (options.sessionTag) headers.set('TrogonAI-Session', options.sessionTag);
    const response = await fetch(path, {
      method: 'POST',
      headers,
      body: init.body ?? null,
      signal: init.signal,
      credentials: 'same-origin',
      mode: 'same-origin',
      redirect: 'error',
      cache: 'no-store',
    });
    checkConflict(response, options, init.signal);
    const state = response.status === 401 ? response.headers.get('TrogonAI-Board-State') : null;
    // An aborted call may answer for a session the page has since left, so its refusal says nothing about this one.
    if ((state === 'sign-in-required' || state === 'token-required') && !init.signal?.aborted) {
      options.onCredentialRefused?.();
    }
    if (!response.ok) {
      const error = (await response.json().catch(() => ({}))) as { message?: unknown; error?: { message?: unknown } };
      const message = error.error?.message ?? error.message;
      throw new Error(typeof message === 'string' && message ? message : `Board request failed (${response.status}).`);
    }
    return response;
  };
}

const Context = createContext<BoardRest | undefined>(undefined);

export function BoardRestProvider({ rest, children }: { rest: BoardRest; children: ReactNode }) {
  return <Context value={rest}>{children}</Context>;
}

export function useBoardRest(): BoardRest {
  const rest = useContext(Context);
  if (!rest) throw new Error('BoardRestProvider is missing.');
  return rest;
}
