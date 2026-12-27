import { render, screen } from '@testing-library/react';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';

import { ConsoleSession } from './components/console-session';
import { DashboardCapabilities } from './components/dashboard-capabilities';

vi.mock(import('./lib/console-mode'), () => ({ sampleData: false }));
beforeEach(() => window.history.replaceState(null, '', '/workflows'));
afterEach(() => {
  vi.unstubAllGlobals();
  window.history.replaceState(null, '', '/');
});

it.each(['proxy', 'direct'])(
  'loads the hosted Workflows route with the %s session and same-origin binary Connect',
  async (mode) => {
    const { proxyAuthConfig, proxyIdentity } = await import('./features/provider-settings/test-support');
    const identity = proxyIdentity();

    const calls: Headers[] = [];
    vi.stubGlobal('fetch', async (path: RequestInfo | URL, init?: RequestInit) => {
      if (path === '/.well-known/trogonai-authentication') return Response.json(proxyAuthConfig);
      if (path === '/auth/session')
        return mode === 'proxy'
          ? Response.json(identity)
          : new Response(null, {
              status: 204,
              headers: { 'x-trogonai-session-seconds': '900', 'trogonai-session': identity.sessionTag },
            });
      if (path === '/api/capabilities')
        return Response.json({ kind: 'DashboardFeatures', spec: { enabled: ['workflows'] } });
      if (
        String(path).startsWith(
          window.location.origin + '/trogonai.workflow_management.v1alpha1.WorkflowManagementService/List',
        ) &&
        init?.credentials === 'same-origin' &&
        init.mode === 'same-origin'
      ) {
        calls.push(new Headers(init.headers));
        return new Response(new Uint8Array(), { headers: { 'content-type': 'application/proto' } });
      }
      return new Response(null, { status: 404 });
    });
    const { default: Console } = await import('./board-console');
    const page = <Console />;
    render(
      mode === 'proxy' ? (
        <DashboardCapabilities value={new Set(['workflows'])}>{page}</DashboardCapabilities>
      ) : (
        <ConsoleSession hosted>{page}</ConsoleSession>
      ),
    );

    expect(await screen.findByText('No runs yet.')).toBeVisible();
    expect(screen.getByRole('link', { name: 'Workflows' })).toHaveAttribute('href', '/workflows');
    expect(screen.queryByRole('link', { name: 'Board' })).toBeNull();
    expect(calls).toHaveLength(2);
    for (const headers of calls) {
      expect(headers.get('TrogonAI-Session')).toBe(identity.sessionTag);
      expect(headers.get('Content-Type')).toBe('application/proto');
      expect(headers.get('Connect-Protocol-Version')).toBe('1');
      expect(headers.has('Authorization')).toBe(false);
      expect(headers.get('traceparent')).toMatch(/^00-[0-9a-f]{32}-[0-9a-f]{16}-01$/);
    }
  },
);
