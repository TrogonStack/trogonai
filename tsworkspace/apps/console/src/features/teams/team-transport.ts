import { Code, ConnectError } from '@connectrpc/connect';
import { createConnectTransport } from '@connectrpc/connect-web';

import { sessionFetch } from '@/lib/console-session';

export function teamTransport(tag: string) {
  return createConnectTransport({
    baseUrl: window.location.origin,
    useBinaryFormat: true,
    defaultTimeoutMs: 15_000,
    fetch: async (url, init) => {
      const trace = crypto.randomUUID().replaceAll('-', '');
      const span = crypto.randomUUID().replaceAll('-', '').slice(0, 16);
      const headers = new Headers(init?.headers);
      headers.set('TrogonAI-Session', tag);
      headers.set('traceparent', `00-${trace}-${span}-01`);
      const reply = await sessionFetch(url, { ...init, headers });
      if (reply.status === 401 || (reply.status === 409 && reply.headers.get('TrogonAI-Session') === 'mismatch'))
        throw new ConnectError('Sign in again.', Code.Unauthenticated);
      return reply;
    },
  });
}
