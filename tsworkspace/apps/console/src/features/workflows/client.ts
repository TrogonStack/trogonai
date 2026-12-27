import { createClient, type Client } from '@connectrpc/connect';
import { createConnectTransport } from '@connectrpc/connect-web';
import { workflowManagement } from '@trogonai/proto';

import { sessionFetch } from '@/lib/console-session';

export type WorkflowClient = Client<typeof workflowManagement.WorkflowManagementService>;
export type Workflow = workflowManagement.Workflow;
export type Run = workflowManagement.Run;

export function workflowClient(tag: string, refuse: () => void): WorkflowClient {
  return createClient(
    workflowManagement.WorkflowManagementService,
    createConnectTransport({
      baseUrl: window.location.origin,
      useBinaryFormat: true,
      defaultTimeoutMs: 70_000,
      interceptors: [
        (next) => (request) => {
          request.header.set('TrogonAI-Session', tag);
          const trace = crypto.randomUUID().replaceAll('-', '');
          const span = crypto.randomUUID().replaceAll('-', '').slice(0, 16);
          request.header.set('traceparent', `00-${trace}-${span}-01`);
          return next(request);
        },
      ],
      fetch: async (url, init) => {
        const reply = await sessionFetch(url, init);
        if (
          !init?.signal?.aborted &&
          (reply.status === 401 || (reply.status === 409 && reply.headers.get('TrogonAI-Session') === 'mismatch'))
        )
          refuse();
        return reply;
      },
    }),
  );
}
