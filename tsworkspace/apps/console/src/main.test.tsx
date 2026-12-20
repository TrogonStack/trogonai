import { act, fireEvent, screen } from '@testing-library/react';
import ReactDOM from 'react-dom/client';
import { afterEach, expect, it, vi } from 'vitest';

const { createFakeBackend } = vi.hoisted(() => ({
  createFakeBackend: vi.fn(() => {
    throw new Error('The credential directory and local dashboard cannot start a demo backend');
  }),
}));
vi.mock('./fake-backend', () => ({ createFakeBackend }));

afterEach(() => {
  vi.unstubAllGlobals();
  vi.unstubAllEnvs();
  vi.doUnmock('./lib/local-console');
  vi.resetModules();
  window.history.replaceState(null, '', '/');
});

async function openConsole(path: string, verify: () => Promise<void>) {
  window.history.replaceState(null, '', path);
  const element = document.createElement('div');
  element.id = 'app';
  document.body.appendChild(element);
  const mount = vi.spyOn(ReactDOM, 'createRoot');
  try {
    await act(async () => {
      await import('./main');
    });
    await act(async () => {
      await vi.dynamicImportSettled();
    });
    await verify();
    expect(createFakeBackend).not.toHaveBeenCalled();
  } finally {
    const root = mount.mock.results[0];
    if (root?.type === 'return') act(() => root.value.unmount());
    mount.mockRestore();
    element.remove();
  }
}

it('opens the live directory independently of the demo and all query parameters', async () => {
  const { stubProviderFetch } = await import('./features/provider-settings/test-support');
  stubProviderFetch(vi.fn());
  vi.doMock('./lib/local-console', () => ({ localConsole: false }));
  await openConsole('/provider-settings?project=other&demo=true&return_to=https://other.test', async () => {
    expect(await screen.findByRole('heading', { name: 'Provider settings' })).toBeInTheDocument();
    expect(await screen.findByRole('textbox', { name: 'Project ID' })).toHaveValue('');
    const signIn = screen.getByRole('button', { name: 'Sign in' });
    expect(signIn).toBeEnabled();
    expect(signIn.closest('form')).toHaveAttribute('action', '/auth/login');
    expect(signIn.closest('form')).toHaveAttribute('method', 'post');
    expect(screen.queryByRole('link', { name: 'Dashboard' })).not.toBeInTheDocument();
  });
});

it('opens the local dashboard with a direct link to Provider Settings', async () => {
  vi.stubEnv('VITE_PROVIDER_CONSOLE_ORIGIN', '');
  vi.stubGlobal('fetch', vi.fn().mockResolvedValue(Response.json({ port: 8319, status: 'unreachable' })));
  await openConsole('/?demo=true&port=9999', async () => {
    expect(await screen.findByRole('heading', { name: 'LLM Gateway' })).toBeVisible();
    expect(await screen.findByText('http://127.0.0.1:8319')).toBeVisible();
    expect(screen.getByRole('link', { name: 'Provider settings' })).toHaveAttribute('href', '/provider-settings');
    expect(screen.getByRole('link', { name: 'Connect account' })).toHaveAttribute(
      'href',
      '/provider-settings?view=personal',
    );
    expect(screen.getByRole('link', { name: /sample data/ })).toHaveAttribute('href', '/providers');
  });
});

it('opens personal OAuth at the configured Console without forwarding local query parameters', async () => {
  vi.stubEnv('VITE_PROVIDER_CONSOLE_ORIGIN', 'https://localhost:8443');
  vi.stubGlobal('fetch', vi.fn().mockResolvedValue(Response.json({ port: 8319, status: 'unreachable' })));
  await openConsole('/?origin=https://other.test&view=personal', async () => {
    const connect = await screen.findByRole('link', { name: 'Connect account' });
    expect(connect).toHaveAttribute('href', 'https://localhost:8443/provider-settings?view=personal');
    expect(connect).toHaveAttribute('referrerpolicy', 'no-referrer');
    expect(screen.getByRole('link', { name: 'Provider settings' })).toHaveAttribute(
      'href',
      'https://localhost:8443/provider-settings',
    );
  });
});

it('explains missing setup without trusting a query-supplied Console address', async () => {
  vi.stubEnv('VITE_PROVIDER_CONSOLE_ORIGIN', '');
  const fetch = vi.fn();
  vi.stubGlobal('fetch', fetch);
  await openConsole('/provider-settings/?origin=https://other.test', async () => {
    expect(await screen.findByRole('heading', { name: 'Connect a provider account' })).toBeVisible();
    expect(screen.getByRole('link', { name: 'Dashboard' })).toHaveAttribute('href', '/');
    expect(screen.getByRole('status')).toHaveTextContent('Start the local demo with Docker Compose');
    fireEvent.click(screen.getByText('Set up local sign-in'));
    expect(screen.getByRole('link', { name: 'local Provider Settings' })).toHaveAttribute(
      'href',
      'https://localhost:8444/provider-settings?view=personal',
    );
    expect(document.querySelector('a[href^="https://other.test"]')).toBeNull();
    expect(screen.queryByRole('link', { name: 'Connect account' })).not.toBeInTheDocument();
    expect(fetch).not.toHaveBeenCalled();
  });
});
