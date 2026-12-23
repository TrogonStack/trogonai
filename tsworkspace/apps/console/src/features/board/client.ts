import { Code, ConnectError, createClient, type Client, type Interceptor } from '@connectrpc/connect';
import { createConnectTransport } from '@connectrpc/connect-web';
import { board } from '@trogonai/proto';

import { sessionEvents } from '@/lib/console-session';

export type BoardClient = Client<typeof board.BoardService>;

function sessionFetch(onCredentialRefused?: () => void): typeof fetch {
  return async (url, init) => {
    const response = await fetch(url, {
      ...init,
      credentials: 'same-origin',
      mode: 'same-origin',
      redirect: 'error',
      cache: 'no-store',
    });
    // The Console server names why it, or Board, refused the credential. In direct sign-in the Console session is the
    // only sign-in this page has, so ask it to recheck and let its own screen offer sign-in. Either answer also asks
    // the Board area to re-read its status, which turns into the token prompt or a sign-in notice.
    const state = response.status === 401 ? response.headers.get('TrogonAI-Board-State') : null;
    if ((state === 'sign-in-required' || state === 'token-required') && !init?.signal?.aborted) {
      if (state === 'sign-in-required') sessionEvents.dispatchEvent(new Event('recheck'));
      onCredentialRefused?.();
    }
    if (response.status === 409 && response.headers.get('TrogonAI-Session') === 'mismatch') {
      if (!init?.signal?.aborted) onCredentialRefused?.();
      throw new ConnectError('Session changed', Code.Unauthenticated);
    }
    return response;
  };
}

// The Console server forwards `/trogonai.board.v1alpha1.BoardService/<Method>` to the Board gateway and attaches
// the credential itself. Page code only names the session it was signed in with, never a bearer token.
export function createBoardClient(
  options: { sessionTag?: string; onCredentialRefused?: () => void } = {},
): BoardClient {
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
    fetch: sessionFetch(options.onCredentialRefused),
    defaultTimeoutMs: 15_000,
    interceptors,
  });
  return createClient(board.BoardService, transport);
}
