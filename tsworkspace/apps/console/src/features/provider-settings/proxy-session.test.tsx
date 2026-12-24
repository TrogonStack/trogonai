// @vitest-environment-options { "url": "https://console.example/provider-settings" }
import { act, fireEvent, render, screen } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';

import { capabilities } from '@/test/dashboard-capabilities';

import { PUBLIC_AUTHENTICATION_PATH } from './auth-config';
import ProviderSettings from './provider-settings';
import { failure, pending, proxyAuthConfig as discovery, proxyIdentity as identity } from './test-support';

const method = discovery.spec.methods[0];

function setup() {
  const request = vi.fn<typeof fetch>().mockResolvedValueOnce(Response.json(discovery));
  vi.stubGlobal('fetch', (path: RequestInfo | URL, init?: RequestInit) =>
    path === '/api/capabilities' ? Promise.resolve(capabilities()) : request(path, init),
  );
  return request;
}

function expectNoDirectLogin() {
  expect(screen.queryByRole('button', { name: /^(Sign in|Switch account)$/ })).toBeNull();
  expect(document.querySelector('form[action="/auth/login"]')).toBeNull();
}

afterEach(() => {
  vi.restoreAllMocks();
  vi.useRealTimers();
  vi.unstubAllGlobals();
  window.history.replaceState(null, '', '/provider-settings');
});

it('waits for proxy verification and offers ingress logout alongside project and personal settings', async () => {
  const session = pending();
  const request = setup().mockReturnValueOnce(session.response);
  render(<ProviderSettings />);
  expectNoDirectLogin();
  expect(screen.queryByRole('textbox', { name: 'Project ID' })).toBeNull();
  await act(async () => session.resolve(Response.json(identity())));
  expect(await screen.findByText('Console Viewer')).toBeVisible();
  expect(screen.getByText('External session')).toBeVisible();
  expect(screen.getByRole('button', { name: 'Sign out' })).toBeEnabled();
  expect(document.querySelector('a[href="/oauth/logout"]')).toBeNull();
  expectNoDirectLogin();
  expect(screen.getByRole('textbox', { name: 'Project ID' })).toBeEnabled();
  expect(request.mock.calls.map(([path]) => path)).toEqual([PUBLIC_AUTHENTICATION_PATH, '/auth/session']);
  expect(request.mock.calls[1][1]).toMatchObject({
    credentials: 'same-origin',
    mode: 'same-origin',
    cache: 'no-store',
    redirect: 'error',
  });
  expect(request.mock.calls[1][1]?.headers).toBeUndefined();
  expect(screen.queryByText('opaque-tag')).toBeNull();
  request.mockResolvedValueOnce(Response.json({ label: 'Personal', project: 'viewer-project', state: 'available' }));
  fireEvent.click(screen.getByRole('button', { name: 'Connect or manage accounts' }));
  expect(await screen.findByRole('button', { name: 'Connect with OAuth' })).toBeVisible();
  expect(request.mock.calls[2][0]).toBe('/auth/provider/status');
  expect(new Headers(request.mock.calls[2][1]?.headers).get('TrogonAI-Session')).toBe('opaque-tag');
  fireEvent.click(screen.getByRole('button', { name: 'Connect with OAuth' }));
  const form = (await screen.findByRole('button', { name: 'Open link' })).closest('form')!;
  expect(Object.fromEntries(new FormData(form))).toEqual({ sessionTag: 'opaque-tag' });
  expectNoDirectLogin();
});

it.each([
  ['absent', () => failure(401, 'unauthenticated')],
  ['expired', () => Response.json({ ...identity(), expiresAtMs: Date.now() - 1 })],
  ['wrong issuer', () => Response.json({ ...identity(), issuer: 'https://other.example' })],
  ['not external', () => Response.json({ ...identity(), external: false })],
  ['empty subject', () => Response.json({ ...identity(), subject: '  ' })],
  ['extra fields', () => Response.json({ ...identity(), extra: 'unexpected' })],
])('keeps personal data hidden when proxy identity is %s', async (_, reply) => {
  window.history.replaceState(null, '', '/provider-settings?view=personal');
  const request = setup().mockResolvedValueOnce(reply());
  render(<ProviderSettings />);
  expect(await screen.findByRole('alert')).toHaveTextContent(/could not verify your session/i);
  expect(screen.queryByText('Console Viewer')).toBeNull();
  expect(screen.queryByRole('textbox', { name: 'Project ID' })).toBeNull();
  expectNoDirectLogin();
  expect(request).toHaveBeenCalledTimes(2);
});

it('shows the subject without a display name and clears it if the backend rejects a project request', async () => {
  const request = setup()
    .mockResolvedValueOnce(Response.json({ ...identity(), displayName: null }))
    .mockResolvedValueOnce(failure(401, 'unauthenticated'));
  render(<ProviderSettings />);
  expect(await screen.findByText('viewer')).toBeVisible();
  fireEvent.change(screen.getByRole('textbox', { name: 'Project ID' }), { target: { value: 'project-a' } });
  fireEvent.click(screen.getByRole('button', { name: 'Find credentials' }));
  expect(await screen.findByRole('alert')).toHaveTextContent(/could not verify your session/i);
  expect(screen.queryByText('viewer')).toBeNull();
  expectNoDirectLogin();
  expect(request).toHaveBeenCalledTimes(3);
  expect(new Headers(request.mock.calls[2][1]?.headers).get('TrogonAI-Session')).toBe('opaque-tag');
});

it('does not issue a personal provider request on inconsistent discovery', async () => {
  window.history.replaceState(null, '', '/provider-settings?view=personal');
  const request = vi
    .fn<typeof fetch>()
    .mockResolvedValueOnce(Response.json({ ...discovery, spec: { ...discovery.spec, methods: [method, method] } }));
  vi.stubGlobal('fetch', request);
  render(<ProviderSettings />);
  expect(await screen.findByText(/authentication configuration is unavailable/i)).toBeVisible();
  expectNoDirectLogin();
  expect(request).toHaveBeenCalledOnce();
});

it('checks once and drops an expired identity when the ingress has no fresh token', async () => {
  vi.useFakeTimers();
  const old = identity();
  const request = setup().mockResolvedValueOnce(Response.json(old)).mockResolvedValueOnce(Response.json(old));
  await act(async () => {
    render(<ProviderSettings />);
  });
  expect(screen.getByText('Console Viewer')).toBeVisible();
  await act(async () => vi.advanceTimersByTimeAsync(60_001));
  expect(screen.queryByText('Console Viewer')).toBeNull();
  expect(screen.getByRole('alert')).toHaveTextContent(/could not verify your session/i);
  expectNoDirectLogin();
  await act(async () => vi.advanceTimersByTimeAsync(60_001));
  expect(request).toHaveBeenCalledTimes(3);
});

it('checks the current identity when the tab returns and never reuses an old project across sessions', async () => {
  const session = identity();
  const request = setup()
    .mockResolvedValueOnce(Response.json(session))
    .mockResolvedValueOnce(Response.json({ ...session, sessionTag: 'other' }));
  render(<ProviderSettings />);
  expect(await screen.findByText('Console Viewer')).toBeVisible();
  fireEvent.change(screen.getByRole('textbox', { name: 'Project ID' }), { target: { value: 'project-a' } });
  fireEvent(document, new Event('visibilitychange'));
  expect(await screen.findByRole('alert')).toHaveTextContent(/could not verify your session/i);
  expect(screen.queryByDisplayValue('project-a')).toBeNull();
  expectNoDirectLogin();
  expect(request.mock.calls[2][0]).toBe('/auth/session');
});

it.each(['project', 'personal'])('handles a changed session during a %s request without retrying', async (view) => {
  if (view === 'personal') window.history.replaceState(null, '', '/provider-settings?view=personal');
  const request = setup()
    .mockResolvedValueOnce(Response.json(identity()))
    .mockResolvedValueOnce(new Response(null, { status: 409, headers: { 'TrogonAI-Session': 'mismatch' } }));
  render(<ProviderSettings />);
  if (view === 'project') {
    fireEvent.change(await screen.findByRole('textbox', { name: 'Project ID' }), { target: { value: 'project-a' } });
    fireEvent.click(screen.getByRole('button', { name: 'Find credentials' }));
  }
  expect(await screen.findByRole('alert')).toHaveTextContent(/could not verify your session/i);
  expectNoDirectLogin();
  expect(request).toHaveBeenCalledTimes(3);
  expect(new Headers(request.mock.calls[2][1]?.headers).get('TrogonAI-Session')).toBe('opaque-tag');
});

it('keeps the active form when the visible tab receives a fresh lifetime for the same session', async () => {
  vi.useFakeTimers();
  const old = identity();
  const request = setup()
    .mockResolvedValueOnce(Response.json(old))
    .mockResolvedValueOnce(Response.json({ ...old, expiresAtMs: old.expiresAtMs + 60_000 }));
  await act(async () => {
    render(<ProviderSettings />);
  });
  fireEvent.change(screen.getByRole('textbox', { name: 'Project ID' }), { target: { value: 'active-project' } });
  await act(async () => vi.advanceTimersByTimeAsync(59_999));
  expect(request).toHaveBeenCalledTimes(2);
  await act(async () => vi.advanceTimersByTimeAsync(10_000));
  expect(request).toHaveBeenCalledTimes(3);
  expect(request.mock.calls[2][0]).toBe('/auth/session');
  expect(screen.getByDisplayValue('active-project')).toBeVisible();
});

it('waits until the tab is visible before rechecking an expired session', async () => {
  vi.useFakeTimers();
  const hidden = vi.spyOn(document, 'hidden', 'get').mockReturnValue(false);
  const old = identity();
  const request = setup()
    .mockResolvedValueOnce(Response.json(old))
    .mockResolvedValueOnce(Response.json({ ...old, expiresAtMs: old.expiresAtMs + 60_000 }));
  await act(async () => {
    render(<ProviderSettings />);
  });
  hidden.mockReturnValue(true);
  fireEvent(document, new Event('visibilitychange'));
  await act(async () => vi.advanceTimersByTimeAsync(60_001));
  expect(request).toHaveBeenCalledTimes(2);
  expect(screen.queryByText('Console Viewer')).toBeNull();
  hidden.mockReturnValue(false);
  await act(async () => {
    fireEvent(document, new Event('visibilitychange'));
  });
  expect(request).toHaveBeenCalledTimes(3);
  expect(screen.getByText('Console Viewer')).toBeVisible();
});

it('never logs out a different ingress session from a stale tab', async () => {
  const old = identity();
  const request = setup()
    .mockResolvedValueOnce(Response.json(old))
    .mockResolvedValueOnce(Response.json({ ...old, sessionTag: 'changed' }));
  render(<ProviderSettings />);
  const logout = await screen.findByRole('button', { name: 'Sign out' });
  fireEvent.click(logout);
  expect(await screen.findByRole('alert')).toHaveTextContent(/could not verify your session/i);
  expect(request.mock.calls.map(([path]) => path)).toEqual([
    PUBLIC_AUTHENTICATION_PATH,
    '/auth/session',
    '/auth/session',
  ]);
});

it('stops checking a rejected session even after a tab returns', async () => {
  vi.useFakeTimers();
  window.history.replaceState(null, '', '/provider-settings?view=personal');
  const request = setup()
    .mockResolvedValueOnce(Response.json(identity()))
    .mockResolvedValueOnce(failure(401, 'unauthenticated'));
  await act(async () => {
    render(<ProviderSettings />);
  });
  expect(screen.getByRole('alert')).toHaveTextContent(/could not verify your session/i);
  await act(async () => {
    fireEvent(document, new Event('visibilitychange'));
  });
  await act(async () => vi.advanceTimersByTimeAsync(60_001));
  expect(request).toHaveBeenCalledTimes(3);
});

it('keeps a project permission denial distinct from an expired proxy session', async () => {
  const request = setup()
    .mockResolvedValueOnce(Response.json(identity()))
    .mockResolvedValueOnce(failure(403, 'permission_denied'));
  render(<ProviderSettings />);
  fireEvent.change(await screen.findByRole('textbox', { name: 'Project ID' }), { target: { value: 'project-a' } });
  fireEvent.click(screen.getByRole('button', { name: 'Find credentials' }));
  expect(await screen.findByRole('alert')).toHaveTextContent(/do not have access/i);
  expect(screen.getByText('Console Viewer')).toBeVisible();
  expectNoDirectLogin();
  expect(request).toHaveBeenCalledTimes(3);
});

it('keeps the directory closed if the proxy session expires while loading capabilities', async () => {
  vi.useFakeTimers();
  const lookup = pending();
  const request = vi
    .fn<typeof fetch>()
    .mockResolvedValueOnce(Response.json(discovery))
    .mockResolvedValueOnce(Response.json(identity()))
    .mockReturnValueOnce(lookup.response);
  vi.stubGlobal('fetch', request);
  await act(async () => {
    render(<ProviderSettings />);
  });
  expect(screen.queryByRole('textbox', { name: 'Project ID' })).toBeNull();
  await act(async () => vi.advanceTimersByTimeAsync(60_001));
  await act(async () => lookup.resolve(capabilities()));
  expect(request.mock.calls.map(([url]) => url)).toEqual([
    PUBLIC_AUTHENTICATION_PATH,
    '/auth/session',
    '/api/capabilities',
  ]);
  expect(screen.queryByText('Console Viewer')).toBeNull();
  expect(screen.getByRole('alert')).toHaveTextContent(/could not verify your session/i);
  expectNoDirectLogin();
});
