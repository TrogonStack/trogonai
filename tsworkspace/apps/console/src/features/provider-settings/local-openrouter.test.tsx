// @vitest-environment-options { "url": "https://localhost:8443/provider-settings" }
import { act, fireEvent, render, screen } from '@testing-library/react';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';

import ProviderSettings from './provider-settings';
import { stubProviderFetch } from './test-support';

const accounts = [
  { label: 'Personal', provider: 'OpenRouter', slot: 'default' },
  { label: 'Work', provider: 'OpenRouter', slot: 'work' },
];
const available = {
  accounts,
  label: 'Personal',
  slot: 'default',
  state: 'available',
  project: 'local',
  authorizationOrigin: 'https://openrouter.ai',
};
const active = { ...available, state: 'active', connectionId: 'local-connection', revision: '1' };
const marker = document.createElement('meta');
const button = (name: string) => screen.getByRole('button', { name });

beforeEach(() => {
  marker.name = 'trogonai-local-oauth';
  marker.content = 'openrouter';
  document.head.append(marker);
});

afterEach(() => {
  marker.remove();
  vi.useRealTimers();
  vi.unstubAllGlobals();
  window.history.replaceState(null, '', '/provider-settings');
});

function open(reply: Response) {
  const request = vi.fn<typeof fetch>().mockResolvedValueOnce(reply);
  vi.stubGlobal('fetch', (url: RequestInfo | URL, options?: RequestInit) =>
    url === '/auth/chatgpt/status'
      ? Promise.resolve(
          Response.json({
            state: 'available',
            intent: 'register',
            deployment: { organization: 'trogonai', environment: 'local', displayName: 'TrogonAI Local' },
          }),
        )
      : request(url, options),
  );
  render(<ProviderSettings />);
  const expand = screen.queryByRole('button', { name: 'Check OpenRouter access' });
  if (expand) fireEvent.click(expand);
  return request;
}

it('offers local OAuth without the hosted directory, then checks and forgets the local connection', async () => {
  const request = open(Response.json(available));
  fireEvent.click(await screen.findByRole('button', { name: 'Connect with OAuth' }));
  const form = (await screen.findByRole('button', { name: 'Open link' })).closest('form')!;
  expect(screen.getByText(/suggested \$0.01 limit and one-hour expiry/)).toBeVisible();
  expect(form).toHaveAttribute('action', '/auth/provider/connect');
  request.mockResolvedValueOnce(Response.json(active));
  vi.useFakeTimers();
  fireEvent.submit(form);
  await act(() => vi.advanceTimersByTimeAsync(3000));
  vi.useRealTimers();
  expect(await screen.findByText(/verify your key with OpenRouter/)).toBeVisible();
  expect(screen.queryByRole('button', { name: /Sign in|Sign out|Back to project credentials|Send prompt/ })).toBeNull();
  expect(screen.queryByRole('textbox')).toBeNull();
  expect(screen.getByRole('link', { name: 'OpenRouter key settings' })).toHaveAttribute(
    'href',
    'https://openrouter.ai/keys',
  );
  request.mockResolvedValueOnce(new Response(null, { status: 503 }));
  fireEvent.click(button('Check again'));
  expect(await screen.findByRole('alert')).toHaveTextContent(/Could not check/);
  request.mockResolvedValueOnce(Response.json(active));
  fireEvent.click(button('Check again'));
  fireEvent.click(await screen.findByRole('button', { name: 'Disconnect account' }));
  expect(screen.getByText(/will remain valid/)).toBeVisible();
  const timeout = vi.spyOn(AbortSignal, 'timeout');
  request.mockResolvedValueOnce(new Response(null, { status: 204 }));
  fireEvent.click(button('Confirm disconnection'));
  expect(await screen.findByText('Disconnected from this browser.')).toBeVisible();
  expect(timeout).toHaveBeenLastCalledWith(50_000);
  timeout.mockRestore();
  expect(request.mock.calls.map(([url]) => url)).toEqual([
    '/auth/provider/status',
    '/auth/provider/status',
    '/auth/provider/status',
    '/auth/provider/status',
    '/auth/provider/disconnect',
  ]);
});

it('keeps the local legacy account ledger and disconnect action without offering an unsupported reconnect route', async () => {
  const request = open(Response.json({ ...active, state: 'reconnect' }));
  expect(await screen.findByText(/disconnect the account, then reconnect with OpenRouter/i)).toBeVisible();
  expect(screen.queryByRole('button', { name: /Check again|Reconnect with OAuth|Connect with OAuth/ })).toBeNull();
  expect(screen.queryByText(/^Connected/)).toBeNull();
  request
    .mockResolvedValueOnce(Response.json({ total: 0, events: [] }))
    .mockResolvedValueOnce(new Response(null, { status: 204 }));
  fireEvent.click(button('Show events'));
  expect(await screen.findByText(/No events recorded/)).toBeVisible();
  fireEvent.click(button('Disconnect account'));
  fireEvent.click(button('Confirm disconnection'));
  expect(await screen.findByRole('button', { name: 'Connect with OAuth' })).toBeVisible();
  expect(request.mock.calls.map(([url, options]) => [url, options?.body?.toString()])).toEqual([
    ['/auth/provider/status', undefined],
    ['/auth/provider/ledger', 'slot=default&connectionId=local-connection'],
    ['/auth/provider/disconnect', 'connectionId=local-connection&revision=1'],
  ]);
});

it('can cancel a pending attempt from the callback tab and rechecks only that slot', async () => {
  window.history.replaceState(null, '', '/provider-settings?oauth=returned&slot=work');
  const work = { ...available, label: 'Work', slot: 'work' };
  const request = open(Response.json({ ...work, state: 'pending' }));
  request.mockResolvedValueOnce(new Response(null, { status: 204 })).mockResolvedValueOnce(Response.json(work));
  fireEvent.click(await screen.findByRole('button', { name: 'Cancel sign-in' }));
  expect(await screen.findByRole('button', { name: 'Connect with OAuth' })).toBeVisible();
  expect(request.mock.calls.map(([url, options]) => [url, options?.body?.toString()])).toEqual([
    ['/auth/provider/status', 'slot=work'],
    ['/auth/provider/cancel', 'slot=work'],
    ['/auth/provider/status', 'slot=work'],
  ]);
});

it('returns to sign-in when the other tab cancels the pending attempt', async () => {
  const request = open(Response.json(available));
  fireEvent.click(await screen.findByRole('button', { name: 'Connect with OAuth' }));
  const form = (await screen.findByRole('button', { name: 'Open link' })).closest('form')!;
  request
    .mockResolvedValueOnce(Response.json({ ...available, state: 'pending' }))
    .mockResolvedValueOnce(Response.json(available));
  vi.useFakeTimers();
  fireEvent.submit(form);
  fireEvent.click(button('Close'));
  await act(() => vi.advanceTimersByTimeAsync(9000));
  expect(request).toHaveBeenCalledTimes(3);
  expect(button('Connect with OAuth')).toBeVisible();
});

it.each([
  ['denied', /declined/],
  ['failed', /could not verify/],
  ['expired', /expired/],
] as const)('stops polling after %s and allows another sign-in', async (localError, message) => {
  window.history.replaceState(null, '', '/provider-settings?view=personal');
  const request = open(Response.json(available));
  fireEvent.click(await screen.findByRole('button', { name: 'Connect with OAuth' }));
  const form = (await screen.findByRole('button', { name: 'Open link' })).closest('form')!;
  request.mockResolvedValueOnce(Response.json({ ...available, localError }));
  vi.useFakeTimers();
  fireEvent.submit(form);
  expect(button('Cancel sign-in')).toBeVisible();
  await act(() => vi.advanceTimersByTimeAsync(9000));
  vi.useRealTimers();
  expect(await screen.findByRole('alert')).toHaveTextContent(message);
  expect(request).toHaveBeenCalledTimes(2);
  fireEvent.click(button('Connect with OAuth'));
  expect(await screen.findByRole('button', { name: 'Open link' })).toBeVisible();
});

it('keeps local errors out of the hosted account contract', async () => {
  marker.remove();
  window.history.replaceState(null, '', '/provider-settings?view=personal');
  stubProviderFetch(vi.fn().mockResolvedValueOnce(Response.json({ ...available, localError: 'denied' })));
  render(<ProviderSettings />);
  expect(await screen.findByRole('alert')).toHaveTextContent(/Could not check/);
  expect(button('Back to project credentials')).toBeVisible();
});
