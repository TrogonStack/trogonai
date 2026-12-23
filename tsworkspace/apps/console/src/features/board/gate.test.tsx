import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { useEffect, useState } from 'react';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { ConsoleSession } from '@/components/console-session';
import { PUBLIC_AUTHENTICATION_PATH } from '@/features/provider-settings/auth-config';
import { proxyAuthConfig, proxyIdentity, publicAuthConfig } from '@/features/provider-settings/test-support';

import { useBoardClient, useBoardSessionTag } from './context';
import { BoardGate } from './gate';
import { useBoardRest } from './rest';

type Reply = { status?: number; body?: unknown; headers?: Record<string, string> };
type Route = (init: RequestInit | undefined) => Reply | Promise<Reply>;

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
        ? await route(init)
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
  const rest = useBoardRest();
  const [failure, setFailure] = useState('');
  const [controller] = useState(() => new AbortController());
  const { signal } = controller;
  const report = (error: unknown) => setFailure(error instanceof Error ? error.message : 'unknown failure');
  return (
    <>
      <button type="button" onClick={() => void client.listBoards({}, { signal }).catch(report)}>
        list boards
      </button>
      <button type="button" onClick={() => void rest(attachment, { signal }).catch(report)}>
        read attachment
      </button>
      <button type="button" onClick={() => controller.abort()}>
        abort calls
      </button>
      <output>{failure}</output>
    </>
  );
}

function SessionTag() {
  return <p>terminal session {useBoardSessionTag() ?? 'none'}</p>;
}

const listBoards = '/trogonai.board.v1alpha1.BoardService/ListBoards';
const attachment = '/board/v1alpha1/boards/brd-1/attachments/att-1';

afterEach(() => {
  vi.restoreAllMocks();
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
      [listBoards]: {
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

  it('keeps Board open on an ordinary conflict', async () => {
    const calls = serve({
      '/board/status': ready('tag_1', 'ada'),
      [listBoards]: { status: 409, body: { code: 'aborted', message: 'The board moved on.' } },
    });
    await userEvent.click(await screen.findByRole('button', { name: 'list boards' }));
    expect(await screen.findByText(/The board moved on/)).toBeInTheDocument();
    expect(screen.getByText('board content')).toBeInTheDocument();
    expect(calls.map((call) => call.path)).toEqual(['/board/status', listBoards]);
  });

  it('gives the terminal the same session', async () => {
    serve({ '/board/status': ready('tag_1', 'ada') });
    expect(await screen.findByText('terminal session tag_1')).toBeInTheDocument();
  });
});

describe('BoardGate behind a trusted proxy', () => {
  const proxy = {
    '/board/status': { body: { state: 'ready', credentials: 'proxy' } },
    [PUBLIC_AUTHENTICATION_PATH]: { body: proxyAuthConfig },
    '/api/capabilities': { body: { kind: 'DashboardFeatures', spec: { enabled: ['provider-settings', 'board'] } } },
  };
  const otherSession = () => ({ ...proxyIdentity(), subject: 'someone-else', sessionTag: 'other-tag' });
  const refused = {
    status: 401,
    body: { code: 'unauthenticated', message: 'Sign in to use Board.' },
    headers: { 'TrogonAI-Board-State': 'sign-in-required' },
  };
  const conflict = { status: 409, body: { code: 'aborted', message: 'The board moved on.' } };
  const paths = (calls: { path: string }[]) => calls.map((call) => call.path);
  const sessionReads = (calls: { path: string }[]) => paths(calls).filter((path) => path === '/auth/session').length;

  function expectSignInPrompt() {
    expect(screen.queryByText('board content')).not.toBeInTheDocument();
    expect(screen.queryByLabelText('Board session')).not.toBeInTheDocument();
    expect(screen.queryByLabelText(/Access token/)).not.toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Reload' })).toBeInTheDocument();
  }

  function stubLocation() {
    const assign = vi.fn();
    vi.stubGlobal('location', { ...window.location, origin: window.location.origin, assign });
    return assign;
  }

  it('names who the proxy verified and sends the session tag with every Board call', async () => {
    const calls = serve({ ...proxy, '/auth/session': { body: proxyIdentity() } });
    expect(await screen.findByText('board content')).toBeInTheDocument();
    expect(within(screen.getByLabelText('Board session')).getByText('Console Viewer')).toHaveAttribute(
      'title',
      proxyIdentity().issuer,
    );
    expect(screen.getByLabelText('Board session').innerHTML).not.toContain('opaque-tag');
    expect(screen.getByText('terminal session opaque-tag')).toBeInTheDocument();
    await userEvent.click(screen.getByRole('button', { name: 'list boards' }));
    await userEvent.click(screen.getByRole('button', { name: 'read attachment' }));
    for (const path of [listBoards, attachment]) {
      const headers = new Headers(calls.find((call) => call.path === path)?.init?.headers);
      expect(headers.get('TrogonAI-Session')).toBe('opaque-tag');
      expect(headers.get('Authorization')).toBeNull();
    }
  });

  it('falls back to the subject when the proxy names no person', async () => {
    serve({ ...proxy, '/auth/session': { body: { ...proxyIdentity(), displayName: null } } });
    expect(await screen.findByText('viewer')).toBeInTheDocument();
  });

  it.each([
    ['has no session', { status: 401 }],
    ['verified a session from another issuer', { body: { ...proxyIdentity(), issuer: 'https://other.example' } }],
    ['cannot check the session', { status: 503 }],
  ])('hides Board without offering a local token when the proxy %s', async (_, session) => {
    const calls = serve({ ...proxy, '/auth/session': session });
    expect(await screen.findByRole('alert')).toHaveTextContent('The proxy could not verify your session');
    expectSignInPrompt();
    expect(paths(calls)).toEqual(['/board/status', PUBLIC_AUTHENTICATION_PATH, '/auth/session']);
  });

  it('keeps Board closed when the Console does not describe a trusted proxy sign-in', async () => {
    const calls = serve({ ...proxy, [PUBLIC_AUTHENTICATION_PATH]: { body: publicAuthConfig } });
    expect(await screen.findByRole('alert')).toHaveTextContent('no Board credential');
    expect(screen.queryByText('board content')).not.toBeInTheDocument();
    expect(paths(calls)).toEqual(['/board/status', PUBLIC_AUTHENTICATION_PATH]);
  });

  it.each(['list boards', 'read attachment'])(
    'stops Board calls after Board refuses the credential to %s',
    async (call) => {
      const calls = serve({
        ...proxy,
        '/auth/session': { body: proxyIdentity() },
        [listBoards]: refused,
        [attachment]: refused,
      });
      await userEvent.click(await screen.findByRole('button', { name: call }));
      expect(await screen.findByRole('alert')).toHaveTextContent('Your Board sign-in is no longer valid');
      expectSignInPrompt();
      const before = calls.length;
      await act(async () => {
        fireEvent(document, new Event('visibilitychange'));
      });
      expect(calls).toHaveLength(before);
    },
  );

  describe.each(['list boards', 'read attachment'])('after the page aborts %s', (call) => {
    it.each([
      ['Board refuses the credential', refused],
      [
        'the Console server says the session was replaced',
        { status: 409, headers: { 'TrogonAI-Session': 'mismatch' } },
      ],
      ['Board reports a conflict', { status: 409 }],
    ] as [string, Reply][])('keeps Board open when %s', async (_, late) => {
      let resolve!: (reply: Reply) => void;
      const promise = new Promise<Reply>((done) => {
        resolve = done;
      });
      const calls = serve({
        ...proxy,
        '/auth/session': { body: proxyIdentity() },
        [listBoards]: () => promise,
        [attachment]: () => promise,
      });
      await userEvent.click(await screen.findByRole('button', { name: call }));
      const path = call === 'list boards' ? listBoards : attachment;
      await waitFor(() => expect(calls.at(-1)?.path).toBe(path));
      await userEvent.click(screen.getByRole('button', { name: 'abort calls' }));
      expect(calls.at(-1)?.init?.signal?.aborted).toBe(true);
      const before = calls.length;
      await act(async () => {
        resolve(late);
        await new Promise((done) => setTimeout(done, 50));
      });
      expect(screen.getByText('board content')).toBeInTheDocument();
      expect(screen.queryByRole('alert')).not.toBeInTheDocument();
      expect(calls).toHaveLength(before);
    });
  });

  it.each(['list boards', 'read attachment'])(
    'stops at once when the Console server says the session was replaced (%s)',
    async (call) => {
      const replaced = { status: 409, headers: { 'TrogonAI-Session': 'mismatch' } };
      const calls = serve({
        ...proxy,
        '/auth/session': { body: proxyIdentity() },
        [listBoards]: replaced,
        [attachment]: replaced,
      });
      await userEvent.click(await screen.findByRole('button', { name: call }));
      expect(await screen.findByRole('alert')).toHaveTextContent('Your Board sign-in is no longer valid');
      expectSignInPrompt();
      expect(sessionReads(calls)).toBe(1);
    },
  );

  it.each([
    ['switches identity', 'list boards', () => ({ body: otherSession() })],
    ['switches identity', 'read attachment', () => ({ body: otherSession() })],
    ['ends', 'list boards', () => ({ status: 401 })],
  ])('rechecks a Board conflict and stops when the session %s (%s)', async (_, call, next) => {
    const calls = serve({
      ...proxy,
      '/auth/session': [{ body: proxyIdentity() }, next()],
      [listBoards]: conflict,
      [attachment]: conflict,
    });
    await userEvent.click(await screen.findByRole('button', { name: call }));
    expect(await screen.findByRole('alert')).toHaveTextContent('The proxy could not verify your session');
    expectSignInPrompt();
    expect(sessionReads(calls)).toBe(2);
  });

  it.each(['list boards', 'read attachment'])(
    'keeps an ordinary conflict on %s when the session is the same',
    async (call) => {
      const calls = serve({
        ...proxy,
        '/auth/session': { body: proxyIdentity() },
        [listBoards]: conflict,
        [attachment]: conflict,
      });
      await userEvent.click(await screen.findByRole('button', { name: call }));
      await waitFor(() => expect(sessionReads(calls)).toBe(2));
      expect(await screen.findByText(/The board moved on/)).toBeInTheDocument();
      expect(screen.getByText('board content')).toBeInTheDocument();
      expect(screen.queryByRole('alert')).not.toBeInTheDocument();
    },
  );

  it('stops when the identity changed while the tab was away', async () => {
    serve({ ...proxy, '/auth/session': [{ body: proxyIdentity() }, { body: otherSession() }] });
    await screen.findByText('board content');
    fireEvent(document, new Event('visibilitychange'));
    expect(await screen.findByRole('alert')).toHaveTextContent('The proxy could not verify your session');
    expectSignInPrompt();
  });

  it('signs out at the ingress after confirming the session the tab shows', async () => {
    const assign = stubLocation();
    const calls = serve({ ...proxy, '/auth/session': { body: proxyIdentity() } });
    await userEvent.click(await screen.findByRole('button', { name: 'Sign out' }));
    await waitFor(() => expect(assign).toHaveBeenCalledExactlyOnceWith('/oauth/logout'));
    expect(sessionReads(calls)).toBe(2);
    expect(screen.getByRole('status')).toHaveTextContent('Signing out');
    expect(screen.queryByText('board content')).not.toBeInTheDocument();
  });

  it('never signs out a newer ingress session from a stale tab', async () => {
    const assign = stubLocation();
    serve({ ...proxy, '/auth/session': [{ body: proxyIdentity() }, { body: otherSession() }] });
    await userEvent.click(await screen.findByRole('button', { name: 'Sign out' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('The proxy could not verify your session');
    expectSignInPrompt();
    expect(assign).not.toHaveBeenCalled();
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
      [listBoards]: {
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
