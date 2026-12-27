import { fireEvent, render, screen, within } from '@testing-library/react';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';

import { ConsoleSession } from '@/components/console-session';
import { capabilities } from '@/test/dashboard-capabilities';

vi.mock(import('@/lib/console-mode'), () => ({ sampleData: false }));

beforeEach(() => window.history.replaceState(null, '', '/boards'));
afterEach(() => {
  vi.unstubAllGlobals();
  window.history.replaceState(null, '', '/');
});

async function openBoard(signOutReplies: Response[] = [], discover = () => capabilities('board')) {
  const fetch = vi.fn(async (path: RequestInfo | URL, _init?: RequestInit) => {
    switch (String(path)) {
      case '/auth/session':
        return new Response(null, {
          status: 204,
          headers: { 'x-trogonai-session-seconds': '3600', 'trogonai-session': 'shown-tag' },
        });
      case '/auth/logout':
        return signOutReplies.shift()!;
      case '/api/capabilities':
        return discover();
      default:
        return Response.json({ state: 'not-configured', credentials: 'none' });
    }
  });
  vi.stubGlobal('fetch', fetch);
  const { default: BoardConsole } = await import('./board-console');
  render(
    <ConsoleSession hosted>
      <BoardConsole />
    </ConsoleSession>,
  );
  expect(await screen.findByText(/Board is not configured/)).toBeVisible();
  return () =>
    fetch.mock.calls
      .filter(([path]) => String(path) === '/auth/logout')
      .map(([, init]) => new Headers(init?.headers).get('TrogonAI-Session'));
}

it('signs out of the shown session from a Board page and offers a retry when that fails', async () => {
  const signedOut = await openBoard([new Response(null, { status: 502 }), new Response(null, { status: 204 })]);
  fireEvent.click(screen.getByRole('button', { name: 'Sign out' }));
  fireEvent.click(await screen.findByRole('button', { name: 'Retry sign-out' }));
  expect(await screen.findByText(/signed out of the Console/)).toBeVisible();
  expect(screen.queryByRole('navigation', { name: 'Primary' })).not.toBeInTheDocument();
  expect(signedOut()).toEqual(['shown-tag', 'shown-tag']);
});

it('keeps a newer session when a stale Board tab signs out', async () => {
  await openBoard([new Response(null, { status: 409, headers: { 'TrogonAI-Session': 'mismatch' } })]);
  fireEvent.click(screen.getByRole('button', { name: 'Sign out' }));
  expect(await screen.findByRole('alert')).toHaveTextContent('signed in again in another tab');
  expect(screen.getByRole('button', { name: 'Reload' })).toBeVisible();
  expect(screen.queryByRole('button', { name: 'Retry sign-out' })).not.toBeInTheDocument();
});

it.each([
  ['Board and Provider settings', () => capabilities('board'), ['Board', 'Provider settings']],
  ['only Board', () => Response.json({ kind: 'DashboardFeatures', spec: { enabled: ['board'] } }), ['Board']],
] as const)('links to the enabled areas with %s enabled', async (_, discover, areas) => {
  await openBoard([], discover);
  const links = within(screen.getByRole('navigation', { name: 'Primary' })).getAllByRole('link');
  expect(links.map((link) => link.textContent)).toEqual(areas);
  expect(screen.getByRole('button', { name: 'Sign out' })).toBeVisible();
});
