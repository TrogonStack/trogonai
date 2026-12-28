// @vitest-environment-options { "url": "https://localhost:8444/provider-settings" }
import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';

import { ConsoleSession } from '@/components/console-session';
import { fixture } from '@/server/testing/local-backend';
import { capabilities } from '@/test/dashboard-capabilities';

import ProviderSettings from './provider-settings';
import { pending } from './test-support';

const plan = {
  state: 'active',
  deployment: { organization: 'example', environment: 'dev', displayName: 'Local account' },
  connectionId: 'a'.repeat(43),
  models: ['model-one'],
};
const button = (name: string) => screen.getByRole('button', { name });
const login = 'Sign in';
const switchAccount = 'Use a different account';
const auth = (ttl = '3600', tag = 'shown-tag') =>
  new Response(null, { status: 204, headers: { 'x-trogonai-session-seconds': ttl, 'trogonai-session': tag } });
const expired = () => new Response(null, { status: 401 });
const failed = () => new Response('private upstream detail', { status: 503 });

function open(session: Response | Promise<Response>) {
  const request = vi.fn<typeof fetch>().mockReturnValueOnce(Promise.resolve(session));
  vi.stubGlobal('fetch', (path: RequestInfo | URL, init?: RequestInit) =>
    path === '/api/capabilities'
      ? Promise.resolve(capabilities('worker-access', 'sample-dashboard', 'request-history'))
      : request(path, init),
  );
  render(
    <ConsoleSession>
      <ProviderSettings local />
    </ConsoleSession>,
  );
  return request;
}

async function active() {
  const request = open(auth()).mockResolvedValueOnce(Response.json(plan));
  await screen.findByText(plan.deployment.displayName);
  fireEvent.change(screen.getByRole('textbox', { name: 'Test prompt' }), { target: { value: 'private draft' } });
  return request;
}

function expectKeycloakSignIn({ allowSwitch = false } = {}) {
  expect(screen.getByRole('heading', { name: 'LLM Gateway' })).toBeVisible();
  const primary = button(login);
  const form = primary.closest('form')!;
  expect(form).toHaveAttribute('action', '/auth/login');
  expect(form).toHaveAttribute('method', 'post');
  expect(form).not.toHaveAttribute('target');
  expect([...new FormData(form)]).toEqual([]);
  expect(primary).not.toHaveAttribute('name');
  expect(screen.getByText(/identity provider may sign you in automatically/i)).toBeVisible();
  expect(screen.queryByText(/password|copy-password|username/i)).toBeNull();
  expect(form.querySelector('input')).toBeNull();
  if (allowSwitch) {
    const alternate = button(switchAccount);
    expect(alternate).toBeEnabled();
    expect(alternate.closest('form')).toBe(form);
    expect(alternate).toHaveAttribute('type', 'submit');
    expect(alternate).toHaveAttribute('name', 'prompt');
    expect(alternate).toHaveAttribute('value', 'login');
  } else {
    expect(screen.queryByRole('button', { name: switchAccount })).toBeNull();
  }
}

function expectHidden() {
  expect(screen.queryByText(plan.deployment.displayName)).toBeNull();
  expect(screen.queryByDisplayValue('private draft')).toBeNull();
  expect(screen.queryByText('ChatGPT plan')).toBeNull();
  expect(screen.queryByRole('button', { name: 'Manage workers' })).toBeNull();
  expect(screen.queryByRole('button', { name: 'Check OpenRouter access' })).toBeNull();
}

afterEach(() => {
  vi.useRealTimers();
  sessionStorage.clear();
  vi.unstubAllGlobals();
  window.history.replaceState(null, '', '/provider-settings');
});

it('checks Console sign-in before accessing providers and uses same-tab login without account data', async () => {
  const { response, resolve } = pending();
  const request = open(response);
  expectHidden();
  expect(screen.getByRole('status')).toHaveTextContent(/checking your console session/i);
  await act(async () => resolve(expired()));
  expectKeycloakSignIn();
  expectHidden();
  expect(request).toHaveBeenCalledTimes(1);
  expect(request).toHaveBeenCalledWith(
    '/auth/session',
    expect.objectContaining({
      method: 'POST',
      cache: 'no-store',
      mode: 'same-origin',
      redirect: 'error',
      credentials: 'same-origin',
    }),
  );
});

it('shows a safe denial without rendering callback details or offering provider enrollment', async () => {
  window.history.replaceState(null, '', '/provider-settings?view=personal&signin=denied&error=private');
  const request = open(expired());
  expect(await screen.findByRole('alert')).toHaveTextContent(/sign-in failed/i);
  expectKeycloakSignIn({ allowSwitch: true });
  expect(screen.queryByText(/private/)).toBeNull();
  expectHidden();
  expect(request).toHaveBeenCalledTimes(1);
});

it('offers an explicit switch when the current identity cannot access the Console', async () => {
  const request = open(new Response(null, { status: 403 }));
  expect(await screen.findByRole('alert')).toHaveTextContent(/sign-in failed/i);
  expectKeycloakSignIn({ allowSwitch: true });
  expectHidden();
  expect(request).toHaveBeenCalledTimes(1);
});

it.each([failed(), auth('3601'), auth('1.1'), new Response(null, { status: 204 })])(
  'keeps provider data hidden while retrying an unverified session %#',
  async (reply) => {
    const request = open(reply);
    expect(await screen.findByRole('alert')).toHaveTextContent(/could not verify/i);
    expect(screen.queryByText(/private/)).toBeNull();
    expectHidden();
    request.mockResolvedValueOnce(auth()).mockResolvedValueOnce(Response.json(plan));
    fireEvent.click(button('Try again'));
    expect(await screen.findByRole('button', { name: 'Manage workers' })).toBeVisible();
    expect(request.mock.calls.map(([path]) => path)).toEqual([
      '/auth/session',
      '/auth/session',
      '/auth/chatgpt/status',
    ]);
  },
);

it('hides accounts immediately on sign-out and only confirms after the Console accepts the request', async () => {
  const request = await active();
  const { response, resolve } = pending();
  request.mockReturnValueOnce(response);
  fireEvent.click(button('Sign out'));
  expectHidden();
  expect(screen.getByRole('status')).toHaveTextContent(/signing out/i);
  await act(async () => resolve(failed()));
  expect(screen.getByRole('alert')).toHaveTextContent(/could not confirm sign-out/i);
  expectHidden();
  request.mockResolvedValueOnce(new Response(null, { status: 204 }));
  fireEvent.click(button('Retry sign-out'));
  expect(await screen.findByRole('button', { name: login })).toBeVisible();
  expect(screen.getByRole('status')).toHaveTextContent(/signed out of the Console.*identity provider/i);
  expectKeycloakSignIn({ allowSwitch: true });
  expect(request.mock.calls.map(([path]) => path)).toEqual([
    '/auth/session',
    '/auth/chatgpt/status',
    '/auth/logout',
    '/auth/logout',
  ]);
});

function expectReplaced() {
  expect(screen.getByRole('alert')).toHaveTextContent(/signed in again in another tab/i);
  expect(button('Reload')).toBeVisible();
  expect(screen.queryByRole('button', { name: 'Retry sign-out' })).toBeNull();
  expect(screen.queryByRole('button', { name: login })).toBeNull();
  expectHidden();
}

it('names the session it shows when signing out, and again on every retry', async () => {
  const request = await active();
  request.mockResolvedValueOnce(failed()).mockResolvedValueOnce(new Response(null, { status: 204 }));
  fireEvent.click(button('Sign out'));
  fireEvent.click(await screen.findByRole('button', { name: 'Retry sign-out' }));
  expect(await screen.findByRole('button', { name: login })).toBeVisible();
  const signOuts = request.mock.calls.filter(([path]) => path === '/auth/logout');
  expect(signOuts.map(([, init]) => new Headers(init?.headers).get('trogonai-session'))).toEqual([
    'shown-tag',
    'shown-tag',
  ]);
});

it('leaves a newer session signed in when a stale tab signs out', async () => {
  const request = await active();
  request.mockResolvedValueOnce(new Response(null, { status: 409, headers: { 'trogonai-session': 'mismatch' } }));
  fireEvent.click(button('Sign out'));
  await screen.findByRole('alert');
  expectReplaced();
  fireEvent.focus(window);
  expect(request).toHaveBeenCalledTimes(3);
});

it('stops when another session replaced the one this tab shows', async () => {
  const request = await active();
  request.mockResolvedValueOnce(auth('3600', 'newer-tag'));
  fireEvent.focus(window);
  await screen.findByRole('alert');
  expectReplaced();
  fireEvent.focus(window);
  expect(request).toHaveBeenCalledTimes(3);
});

it.each(['Check connection', 'Manage workers', 'Show events', 'Check OpenRouter access', 'Send test prompt'])(
  'clears the view on Console expiry during %s without resubmitting the request',
  async (action) => {
    const request = await active();
    request.mockResolvedValueOnce(expired()).mockResolvedValueOnce(expired());
    fireEvent.click(button(action));
    await screen.findByRole('button', { name: login });
    expect(screen.getByRole('status')).toHaveTextContent(/session expired/i);
    expectHidden();
    expect(request).toHaveBeenCalledTimes(4);
    expect(request.mock.calls[3][0]).toEqual('/auth/session');
  },
);

it('preserves the draft and shows an upstream authorization error when the Console is still signed in', async () => {
  const request = await active();
  request
    .mockResolvedValueOnce(Response.json({ error: 'auth-rejected' }, { status: 401 }))
    .mockResolvedValueOnce(auth());
  fireEvent.click(button('Send test prompt'));
  expect(await screen.findByRole('alert')).toHaveTextContent(/provider declined/i);
  expect(screen.getByDisplayValue('private draft')).toBeVisible();
  expect(button('Sign out')).toBeVisible();
  expect(request.mock.calls.map(([path]) => path)).toEqual([
    '/auth/session',
    '/auth/chatgpt/status',
    '/auth/chatgpt/test',
    '/auth/session',
  ]);
});

it('removes account controls at the session deadline without polling the provider', async () => {
  vi.useFakeTimers();
  const request = open(auth('5')).mockResolvedValueOnce(Response.json(plan));
  await act(() => vi.advanceTimersByTimeAsync(100));
  expect(button('Manage workers')).toBeVisible();
  expect(screen.queryByRole('button', { name: login })).toBeNull();
  await act(() => vi.advanceTimersByTimeAsync(5000));
  expectKeycloakSignIn();
  expectHidden();
  expect(request).toHaveBeenCalledTimes(2);
});

it('clears stale data on pagehide and requires fresh authorization after browser history restoration', async () => {
  const request = await active();
  fireEvent(window, new PageTransitionEvent('pagehide', { persisted: true }));
  expectHidden();
  request.mockResolvedValueOnce(expired());
  fireEvent(window, new PageTransitionEvent('pageshow', { persisted: true }));
  await screen.findByRole('button', { name: login });
  expectHidden();
  expect(request.mock.calls.map(([path]) => path)).toEqual(['/auth/session', '/auth/chatgpt/status', '/auth/session']);
});

it('ignores an outstanding session check after another tab signs out', async () => {
  let signOut!: () => void;
  vi.stubGlobal(
    'BroadcastChannel',
    class {
      set onmessage(callback: (event: { data: string }) => void) {
        signOut = () => callback({ data: 'signed-out' });
      }
      close() {}
    },
  );
  const request = await active();
  const { response, resolve } = pending();
  request.mockReturnValueOnce(response);
  fireEvent.focus(window);
  expect(request.mock.calls.at(-1)?.[0]).toEqual('/auth/session');
  act(() => signOut());
  expectHidden();
  await act(async () => resolve(auth()));
  expectHidden();
  expect(button(login)).toBeVisible();
  expect(request).toHaveBeenCalledTimes(3);
});

it.each(['0', '-1'])('does not mount accounts with %s seconds remaining', async (ttl) => {
  const request = open(auth(ttl));
  expect(await screen.findByRole('button', { name: login })).toBeVisible();
  expect(screen.getByRole('status')).toHaveTextContent(/session expired/i);
  expectHidden();
  expect(request).toHaveBeenCalledTimes(1);
});

it.each([
  ['/provider-settings?view=personal#/projects/example', '/projects/example'],
  ['/teams?ignored=1#ignored', '/teams'],
  ['/provider-settings?view=personal#//other.test', null],
  ['/provider-settings?view=personal#/projects?next=other', null],
  ['/provider-settings?view=personal#/auth/logout', null],
  ['/provider-settings?view=personal', null],
] as const)('only remembers a dashboard pathname in this tab on sign-in from %s', async (path, destination) => {
  window.history.replaceState(null, '', path);
  sessionStorage.setItem('trogonai.console.return-path', '/gateway');
  open(expired());
  const primary = await screen.findByRole('button', { name: login });
  const form = primary.closest('form')!;
  fireEvent.submit(form);
  expect([...new FormData(form)]).toEqual([]);
  expect(primary).not.toHaveAttribute('name');
  expect(sessionStorage.getItem('trogonai.console.return-path')).toBe(destination);
});

it('uses a saved dashboard path once after sign-in, before loading any accounts', async () => {
  window.history.replaceState(null, '', '/provider-settings?view=personal');
  sessionStorage.setItem('trogonai.console.return-path', '/keys/backends/new');
  const replace = vi.fn();
  vi.stubGlobal('location', { ...window.location, replace });
  const { response, resolve } = pending();
  const request = open(response);
  expect(replace).not.toHaveBeenCalled();
  await act(async () => resolve(auth()));
  expect(replace).toHaveBeenCalledExactlyOnceWith('https://localhost:8444/keys/backends/new');
  expect(sessionStorage.getItem('trogonai.console.return-path')).toBeNull();
  expectHidden();
  expect(request).toHaveBeenCalledTimes(1);
});

it.each(['//other.test/projects', 'https://other.test', '/\\other.test', 'javascript:alert(1)', '/projects/%2fother'])(
  'discards a tampered return value after successful sign-in (%#)',
  async (destination) => {
    window.history.replaceState(null, '', '/provider-settings?view=personal');
    sessionStorage.setItem('trogonai.console.return-path', destination);
    const request = open(auth()).mockResolvedValueOnce(Response.json(plan));
    expect(await screen.findByRole('button', { name: 'Manage workers' })).toBeVisible();
    expect(sessionStorage.getItem('trogonai.console.return-path')).toBeNull();
    expect(request).toHaveBeenCalledTimes(2);
  },
);
it('discards a saved destination after the deployment disables that page', async () => {
  window.history.replaceState(null, '', '/provider-settings?view=personal');
  sessionStorage.setItem('trogonai.console.return-path', '/gateway');
  const replace = vi.fn();
  vi.stubGlobal('location', { ...window.location, replace });
  open(auth()).mockResolvedValueOnce(Response.json(plan));
  expect(await screen.findByRole('button', { name: 'Manage workers' })).toBeVisible();
  expect(replace).not.toHaveBeenCalled();
  expect(sessionStorage.getItem('trogonai.console.return-path')).toBeNull();
  expect(screen.queryByRole('link', { name: 'Gateway dashboard' })).toBeNull();
});

it('does not extend the session while waiting for capabilities', async () => {
  vi.useFakeTimers();
  const lookup = pending();
  const request = vi.fn<typeof fetch>().mockResolvedValueOnce(auth('2')).mockReturnValueOnce(lookup.response);
  vi.stubGlobal('fetch', request);
  await act(async () => {
    render(
      <ConsoleSession>
        <ProviderSettings local />
      </ConsoleSession>,
    );
  });
  expectHidden();
  await act(async () => vi.advanceTimersByTimeAsync(2_001));
  await act(async () => lookup.resolve(capabilities()));
  expect(request.mock.calls.map(([url]) => url)).toEqual(['/auth/session', '/api/capabilities']);
  expect(screen.getByRole('status')).toHaveTextContent(/session expired/i);
  expectHidden();
});

function openHosted(session: Response, available = capabilities('board')) {
  const request = vi
    .fn<typeof fetch>()
    .mockReturnValueOnce(Promise.resolve(session))
    .mockResolvedValueOnce(available);
  vi.stubGlobal('fetch', request);
  render(
    <ConsoleSession hosted>
      <p>Hosted page</p>
    </ConsoleSession>,
  );
  return request;
}

it.each([
  '/boards/brd-1/issues/ISS-1',
  '/boards/brd-1/channels?view=tasks&thread=thr-2&message=m-2#comment',
  '/boards/brd-1/issues/ISS-1#comment?detail',
])('restores the hosted Board destination %s once after sign-in', async (path) => {
  window.history.replaceState(null, '', path);
  openHosted(expired());
  fireEvent.submit((await screen.findByRole('button', { name: 'Sign in' })).closest('form')!);
  expect(sessionStorage.getItem('trogonai.console.return-path')).toBe(path);
  cleanup();

  window.history.replaceState(null, '', '/provider-settings');
  const replace = vi.fn();
  vi.stubGlobal('location', { ...window.location, replace });
  openHosted(auth());
  await waitFor(() => expect(replace).toHaveBeenCalledExactlyOnceWith(`https://localhost:8444${path}`));
  expect(sessionStorage.getItem('trogonai.console.return-path')).toBeNull();
});

it('preserves the selected environment in the hosted NATS Administration destination', async () => {
  const path = '/nats-administration?environmentId=staging';
  window.history.replaceState(null, '', '/provider-settings?view=personal#' + path);
  openHosted(expired());
  fireEvent.submit((await screen.findByRole('button', { name: 'Sign in' })).closest('form')!);
  expect(sessionStorage.getItem('trogonai.console.return-path')).toBe(path);
  cleanup();

  window.history.replaceState(null, '', '/provider-settings');
  const replace = vi.fn();
  vi.stubGlobal('location', { ...window.location, replace });
  openHosted(auth(), capabilities('nats-administration'));
  await waitFor(() => expect(replace).toHaveBeenCalledExactlyOnceWith(`https://localhost:8444${path}`));
  expect(sessionStorage.getItem('trogonai.console.return-path')).toBeNull();
});

it('restores a NATS destination from the real hosted redirect through sign-in', async () => {
  const consoleOrigin = 'https://localhost:8444';
  const server = await fixture(
    (_, res) => res.writeHead(500).end(),
    consoleOrigin,
    undefined,
    undefined,
    ['provider-settings', 'nats-administration'],
    'relay',
  );
  const redirect = await server.send('/nats-administration?environmentId=staging', { method: 'GET' });
  expect(redirect).toMatchObject({
    status: 303,
    headers: { location: '/provider-settings?view=personal#/nats-administration?environmentId=staging' },
  });
  expect((await server.send('/provider-settings?view=personal', { method: 'GET' })).status).toBe(200);

  window.history.replaceState(null, '', redirect.headers.location!);
  openHosted(expired(), capabilities('nats-administration'));
  fireEvent.submit((await screen.findByRole('button', { name: 'Sign in' })).closest('form')!);
  expect(sessionStorage.getItem('trogonai.console.return-path')).toBe('/nats-administration?environmentId=staging');
  cleanup();

  window.history.replaceState(null, '', '/provider-settings');
  const replace = vi.fn();
  vi.stubGlobal('location', { ...window.location, replace });
  openHosted(auth(), capabilities('nats-administration'));
  await waitFor(() =>
    expect(replace).toHaveBeenCalledExactlyOnceWith('https://localhost:8444/nats-administration?environmentId=staging'),
  );
});

it.each([
  '/keys/backends/new',
  '//other.test/boards?view=tasks',
  '/boards/../boards#comment',
  '/boards/%2e%2e/boards?view=tasks',
])('discards invalid hosted destinations such as %s', async (path) => {
  window.history.replaceState(null, '', '/provider-settings');
  sessionStorage.setItem('trogonai.console.return-path', path);
  const replace = vi.fn();
  vi.stubGlobal('location', { ...window.location, replace });
  openHosted(auth());
  expect(await screen.findByText('Hosted page')).toBeVisible();
  expect(replace).not.toHaveBeenCalled();
  expect(sessionStorage.getItem('trogonai.console.return-path')).toBeNull();
});

it.each([
  ['/provider-settings?view=personal', 'personal'],
  ['/provider-settings', null],
] as const)('keeps the settings view on hosted sign-in from %s', async (path, view) => {
  window.history.replaceState(null, '', path);
  sessionStorage.setItem('trogonai.console.return-path', '/boards/brd-1');
  openHosted(expired());
  fireEvent.submit((await screen.findByRole('button', { name: 'Sign in' })).closest('form')!);
  expect(sessionStorage.getItem('trogonai.provider-settings.return-view')).toBe(view);
  expect(sessionStorage.getItem('trogonai.console.return-path')).toBeNull();
});
