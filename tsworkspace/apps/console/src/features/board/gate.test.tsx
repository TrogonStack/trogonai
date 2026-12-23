import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { useEffect } from 'react';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { ConsoleSession } from '@/components/console-session';

import { useBoardClient, useBoardSessionTag } from './context';
import { BoardGate } from './gate';

type Reply = { status?: number; body?: unknown; headers?: Record<string, string> };
type Route = (init: RequestInit | undefined) => Reply;

// Answers each path from its own list of replies; the last reply repeats.
function serve(routes: Record<string, Reply | Reply[] | Route>) {
  const calls: { path: string; init?: RequestInit }[] = [];
  const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const path = new URL(String(input), window.location.origin).pathname;
    calls.push({ path, init });
    const route = routes[path];
    if (route === undefined) return new Response(null, { status: 404 });
    const reply =
      typeof route === 'function'
        ? route(init)
        : Array.isArray(route)
          ? route.length > 1
            ? route.shift()!
            : route[0]
          : route;
    const status = reply.status ?? 200;
    return new Response(reply.body === undefined || status === 204 ? null : JSON.stringify(reply.body), {
      status,
      headers: { 'Content-Type': 'application/json', ...reply.headers },
    });
  });
  vi.stubGlobal('fetch', fetchMock);
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  render(
    <QueryClientProvider client={queryClient}>
      <BoardGate>
        <p>board content</p>
        <ListBoards />
        <SessionTag />
      </BoardGate>
    </QueryClientProvider>,
  );
  return calls;
}

// Calls Board through the client the gate provides, the way every Board screen does.
function ListBoards() {
  const client = useBoardClient();
  return (
    <button type="button" onClick={() => void client.listBoards({}).catch(() => undefined)}>
      list boards
    </button>
  );
}

function SessionTag() {
  return <p>terminal session {useBoardSessionTag() ?? 'none'}</p>;
}

afterEach(() => {
  vi.unstubAllGlobals();
  window.history.replaceState(null, '', '/');
});

describe('BoardGate', () => {
  it('reports an unconfigured upstream', async () => {
    serve({ '/board/status': { body: { state: 'not-configured', credentials: 'none' } } });
    expect(await screen.findByRole('alert')).toHaveTextContent('Board is not configured for this Console');
    expect(screen.queryByText('board content')).not.toBeInTheDocument();
  });

  it('reports a missing credential and hides the Board controls', async () => {
    serve({ '/board/status': { body: { state: 'credential-unavailable', credentials: 'none' } } });
    expect(await screen.findByRole('alert')).toHaveTextContent('no Board credential');
    expect(screen.queryByText('board content')).not.toBeInTheDocument();
    expect(screen.queryByLabelText(/Access token/)).not.toBeInTheDocument();
  });

  it('renders the area when the server holds the credential', async () => {
    serve({ '/board/status': { body: { state: 'ready', credentials: 'server' } } });
    expect(await screen.findByText('board content')).toBeInTheDocument();
    expect(screen.queryByLabelText('Board session')).not.toBeInTheDocument();
  });
});

describe('BoardGate with direct sign-in', () => {
  it('asks the person to sign in again when Board needs a sign-in', async () => {
    serve({ '/board/status': { body: { state: 'sign-in-required', credentials: 'session' } } });
    expect(await screen.findByRole('alert')).toHaveTextContent('Your Board sign-in is no longer valid');
    expect(screen.getByRole('button', { name: 'Reload' })).toBeInTheDocument();
    expect(screen.queryByText('board content')).not.toBeInTheDocument();
  });

  it('names who Board sees, as the old Board page did', async () => {
    serve({
      '/board/status': {
        body: {
          state: 'ready',
          credentials: 'session',
          identity: { issuer: 'https://idp.example', subject: 'person-1', displayName: 'ada' },
        },
      },
    });
    expect(await screen.findByText('board content')).toBeInTheDocument();
    const name = screen.getByText('ada');
    expect(name).toHaveAttribute('title', 'https://idp.example');
  });

  it('falls back to the subject when the token names no person', async () => {
    serve({
      '/board/status': {
        body: {
          state: 'ready',
          credentials: 'session',
          identity: { issuer: 'https://idp.example', subject: 'person-1' },
        },
      },
    });
    expect(await screen.findByText('person-1')).toBeInTheDocument();
  });

  it('leaves signing out to the Console shell', async () => {
    serve({
      '/board/status': { body: { state: 'ready', credentials: 'session', identity: { issuer: 'i', subject: 's' } } },
    });
    expect(await screen.findByText('board content')).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: /sign out/i })).not.toBeInTheDocument();
  });

  it('shows the sign-in notice when the Console server or Board refuses the credential', async () => {
    serve({
      '/board/status': [
        { body: { state: 'ready', credentials: 'session', identity: { issuer: 'i', subject: 's' } } },
        { body: { state: 'sign-in-required', credentials: 'session' } },
      ],
      '/trogonai.board.v1alpha1.BoardService/ListBoards': {
        status: 401,
        body: { code: 'unauthenticated', message: 'Sign in to use Board.' },
        headers: { 'TrogonAI-Board-State': 'sign-in-required' },
      },
    });
    await userEvent.click(await screen.findByRole('button', { name: 'list boards' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('Your Board sign-in is no longer valid');
    expect(screen.queryByText('board content')).not.toBeInTheDocument();
  });
});

describe('BoardGate when the direct sign-in was replaced', () => {
  const ready = (sessionTag: string, displayName: string) => ({
    body: {
      state: 'ready',
      credentials: 'session',
      sessionTag,
      identity: { issuer: 'https://idp.example', subject: displayName, displayName },
    },
  });
  const listBoards = '/trogonai.board.v1alpha1.BoardService/ListBoards';

  it('names the session it shows on every Board call and asks to reload once that session is replaced', async () => {
    const calls = serve({
      '/board/status': [ready('tag_1', 'ada'), ready('tag_2', 'grace')],
      [listBoards]: { status: 409, headers: { 'TrogonAI-Session': 'mismatch' } },
    });
    await userEvent.click(await screen.findByRole('button', { name: 'list boards' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('Your Board sign-in is no longer valid');
    // The tab never adopts the other sign-in, so nothing written for one person is sent as another.
    expect(screen.queryByText('board content')).not.toBeInTheDocument();
    expect(screen.queryByText('grace')).not.toBeInTheDocument();
    const sent = calls.filter((call) => call.path === listBoards);
    expect(sent.map((call) => new Headers(call.init?.headers).get('TrogonAI-Session'))).toEqual(['tag_1']);
  });

  it('gives the terminal the same session', async () => {
    serve({ '/board/status': ready('tag_1', 'ada') });
    expect(await screen.findByText('terminal session tag_1')).toBeInTheDocument();
  });
});

describe('BoardGate with local token entry', () => {
  it('sends a pasted token to the Console server and never keeps it in the page', async () => {
    const calls = serve({
      '/board/status': [
        { body: { state: 'token-required', credentials: 'token-entry' } },
        { body: { state: 'ready', credentials: 'token-entry' } },
      ],
      '/board/token': { status: 204 },
    });
    const field = await screen.findByLabelText('Access token (Local development only)');
    expect(field).toHaveAttribute('type', 'password');
    await userEvent.type(field, 'aaa.bbb.ccc');
    await userEvent.click(screen.getByRole('button', { name: 'Use token' }));
    expect(await screen.findByText('board content')).toBeInTheDocument();
    const saved = calls.find((call) => call.path === '/board/token');
    expect(saved?.init?.method).toBe('POST');
    expect(JSON.parse(String(saved?.init?.body))).toEqual({ token: 'aaa.bbb.ccc' });
    expect(window.localStorage.length).toBe(0);
    expect(window.sessionStorage.length).toBe(0);
    expect(document.body.innerHTML).not.toContain('aaa.bbb.ccc');
  });

  it('says so when the server refuses the token, and clears the field', async () => {
    serve({
      '/board/status': { body: { state: 'token-required', credentials: 'token-entry' } },
      '/board/token': { status: 400, body: { code: 'invalid_argument' } },
    });
    const field = await screen.findByLabelText('Access token (Local development only)');
    await userEvent.type(field, 'not a token');
    await userEvent.click(screen.getByRole('button', { name: 'Use token' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('did not accept that token');
    expect(field).toHaveValue('');
  });

  it('forgets the token on the server and asks for another', async () => {
    const calls = serve({
      '/board/status': [
        { body: { state: 'ready', credentials: 'token-entry' } },
        { body: { state: 'token-required', credentials: 'token-entry' } },
      ],
      '/board/token': { status: 204 },
    });
    await userEvent.click(await screen.findByRole('button', { name: 'Forget token' }));
    expect(await screen.findByLabelText('Access token (Local development only)')).toBeInTheDocument();
    expect(calls.find((call) => call.path === '/board/token')?.init?.method).toBe('DELETE');
  });

  it('asks for a new token when Board refuses the pasted one', async () => {
    serve({
      '/board/status': [
        { body: { state: 'ready', credentials: 'token-entry' } },
        { body: { state: 'token-required', credentials: 'token-entry' } },
      ],
      '/trogonai.board.v1alpha1.BoardService/ListBoards': {
        status: 401,
        body: { code: 'unauthenticated' },
        headers: { 'TrogonAI-Board-State': 'token-required' },
      },
    });
    await userEvent.click(await screen.findByRole('button', { name: 'list boards' }));
    await waitFor(() => expect(screen.queryByText('board content')).not.toBeInTheDocument());
    expect(screen.getByLabelText('Access token (Local development only)')).toBeInTheDocument();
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
      if (path === '/api/capabilities')
        return new Response(
          JSON.stringify({ kind: 'DashboardFeatures', spec: { enabled: ['provider-settings', 'board'] } }),
          {
            headers: { 'Content-Type': 'application/json' },
          },
        );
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
    window.history.replaceState({}, '', '/provider-settings');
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
      '/api/capabilities',
      '/board/status',
      '/trogonai.board.v1alpha1.BoardService/ListTenantIssueDefinitions',
      '/auth/session',
    ]);
  });
});
