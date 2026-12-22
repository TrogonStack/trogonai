import { Code, ConnectError, createClient, type Client, type Interceptor } from '@connectrpc/connect';
import { createConnectTransport } from '@connectrpc/connect-web';
import { board } from '@trogonai/proto';

import { sessionEvents } from '@/lib/console-session';

export type BoardClient = Client<typeof board.BoardService>;

const sessionFetch: typeof fetch = async (url, init) => {
  const response = await fetch(url, {
    ...init,
    credentials: 'same-origin',
    mode: 'same-origin',
    redirect: 'error',
    cache: 'no-store',
  });
  // In direct sign-in the Console session is the only sign-in this page has. When the Console server finds no live
  // session for a Board call, ask the session to recheck, so its own screen offers sign-in instead of an empty Board.
  if (
    response.status === 401 &&
    response.headers.get('TrogonAI-Board-State') === 'sign-in-required' &&
    !init?.signal?.aborted
  ) {
    sessionEvents.dispatchEvent(new Event('recheck'));
  }
  if (response.status === 409 && response.headers.get('TrogonAI-Session') === 'mismatch') {
    throw new ConnectError('Session changed', Code.Unauthenticated);
  }
  return response;
};

// The Console server forwards `/trogonai.board.v1alpha1.BoardService/<Method>` to the Board gateway and attaches
// the credential itself. Page code only names the session it was signed in with, never a bearer token.
export function createBoardClient(options: { sessionTag?: string } = {}): BoardClient {
  const interceptors: Interceptor[] = options.sessionTag
    ? [
        (next) => (request) => {
          request.header.set('TrogonAI-Session', options.sessionTag!);
          return next(request);
        },
      ]
    : [];
  const transport = createConnectTransport({
    baseUrl: window.location.origin,
    useBinaryFormat: true,
    fetch: sessionFetch,
    defaultTimeoutMs: 15_000,
    interceptors,
  });
  return createClient(board.BoardService, transport);
}
