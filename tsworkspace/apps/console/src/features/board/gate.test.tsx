import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { render, screen } from '@testing-library/react';
import { useEffect } from 'react';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { ConsoleSession } from '@/components/console-session';

import { useBoardClient } from './context';
import { BoardGate } from './gate';

function serve(status: unknown) {
  vi.stubGlobal(
    'fetch',
    vi.fn(async () => new Response(JSON.stringify(status), { headers: { 'Content-Type': 'application/json' } })),
  );
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  render(
    <QueryClientProvider client={queryClient}>
      <BoardGate>
        <p>board content</p>
      </BoardGate>
    </QueryClientProvider>,
  );
}

afterEach(() => vi.unstubAllGlobals());

describe('BoardGate', () => {
  it('reports an unconfigured upstream', async () => {
    serve({ state: 'not-configured', credentials: 'none' });
    expect(await screen.findByRole('alert')).toHaveTextContent('Board is not configured for this Console');
    expect(screen.queryByText('board content')).not.toBeInTheDocument();
  });

  it('reports a missing credential', async () => {
    serve({ state: 'credential-unavailable', credentials: 'none' });
    expect(await screen.findByRole('alert')).toHaveTextContent('no Board credential');
  });

  it('renders the area when the server holds the credential', async () => {
    serve({ state: 'ready', credentials: 'server' });
    expect(await screen.findByText('board content')).toBeInTheDocument();
  });

  it('offers Console sign-in when the Console server finds no live session for a Board call', async () => {
    let sessions = 0;
    const request = vi.fn(async (url: string | URL | Request) => {
      const path = new URL(String(url), window.location.origin).pathname;
      if (path === '/auth/session') {
        sessions += 1;
        return sessions === 1
          ? new Response(null, { status: 204, headers: { 'x-trogonai-session-seconds': '600' } })
          : new Response(null, { status: 401 });
      }
      if (path === '/board/status')
        return new Response(JSON.stringify({ state: 'ready', credentials: 'server' }), {
          headers: { 'Content-Type': 'application/json' },
        });
      return new Response(JSON.stringify({ code: 'unauthenticated', message: 'Sign in to use Board.' }), {
        status: 401,
        headers: { 'Content-Type': 'application/json', 'TrogonAI-Board-State': 'sign-in-required' },
      });
    });
    vi.stubGlobal('fetch', request);
    function Caller() {
      const client = useBoardClient();
      useEffect(() => {
        client.listTenantIssueDefinitions({}).catch(() => undefined);
      }, [client]);
      return <p>board content</p>;
    }
    const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    render(
      <ConsoleSession hosted>
        <QueryClientProvider client={queryClient}>
          <BoardGate>
            <Caller />
          </BoardGate>
        </QueryClientProvider>
      </ConsoleSession>,
    );
    expect(await screen.findByText(/session expired/i)).toBeInTheDocument();
    expect(screen.getByRole('button', { name: /sign in/i })).toBeInTheDocument();
    expect(screen.queryByText('board content')).not.toBeInTheDocument();
    // The Board call came first, and its refusal is what sent the session back to the Console for a recheck.
    expect(request.mock.calls.map(([url]) => new URL(String(url), window.location.origin).pathname)).toEqual([
      '/auth/session',
      '/board/status',
      '/trogonai.board.v1alpha1.BoardService/ListTenantIssueDefinitions',
      '/auth/session',
    ]);
  });
});
