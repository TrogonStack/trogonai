import { act, screen } from '@testing-library/react';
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
  vi.doMock('./lib/local-console', () => ({ localConsole: false }));
  await openConsole('/provider-settings?project=other&demo=true&return_to=https://other.test', async () => {
    expect(await screen.findByRole('heading', { name: 'Provider settings' })).toBeInTheDocument();
    expect(screen.getByRole('textbox', { name: 'Project ID' })).toHaveValue('');
    const signIn = screen.getByRole('button', { name: 'Sign in' });
    expect(signIn).toBeEnabled();
    expect(signIn.closest('form')).toHaveAttribute('action', '/auth/login');
    expect(signIn.closest('form')).toHaveAttribute('method', 'post');
    expect(screen.queryByRole('link', { name: 'Dashboard' })).not.toBeInTheDocument();
  });
});

it('opens the local dashboard with a direct link to Provider Settings', async () => {
  vi.stubGlobal('fetch', vi.fn().mockResolvedValue(Response.json({ port: 8319, status: 'unreachable' })));
  await openConsole('/?demo=true&port=9999', async () => {
    expect(await screen.findByRole('heading', { name: 'LLM Gateway' })).toBeVisible();
    expect(await screen.findByText('http://127.0.0.1:8319')).toBeVisible();
    expect(screen.getByRole('link', { name: 'Provider settings' })).toHaveAttribute('href', '/provider-settings');
    expect(screen.getByRole('link', { name: /sample data/ })).toHaveAttribute('href', '/providers');
  });
});

it('offers a return path from local settings without submitting to a missing relay', async () => {
  const fetch = vi.fn();
  vi.stubGlobal('fetch', fetch);
  await openConsole('/provider-settings/?view=personal', async () => {
    expect(await screen.findByRole('heading', { name: 'Provider settings' })).toBeVisible();
    expect(screen.getByRole('link', { name: 'Dashboard' })).toHaveAttribute('href', '/');
    expect(screen.queryByRole('button', { name: /Sign in|Switch account/ })).not.toBeInTheDocument();
    expect(screen.getByRole('textbox', { name: 'Project ID' })).toBeDisabled();
    expect(fetch).not.toHaveBeenCalled();
  });
});
