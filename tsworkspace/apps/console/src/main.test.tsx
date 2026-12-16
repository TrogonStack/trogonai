import { act, screen } from '@testing-library/react';
import ReactDOM from 'react-dom/client';
import { expect, it, vi } from 'vitest';

const { createFakeBackend } = vi.hoisted(() => ({
  createFakeBackend: vi.fn(() => {
    throw new Error('The credential directory cannot start a demo backend');
  }),
}));
vi.mock('./fake-backend', () => ({ createFakeBackend }));

it('opens the live directory independently of the demo and all query parameters', async () => {
  window.history.replaceState(null, '', '/provider-settings?project=other&demo=true&return_to=https://other.test');
  const element = document.createElement('div');
  element.id = 'app';
  document.body.appendChild(element);
  const mount = vi.spyOn(ReactDOM, 'createRoot');
  try {
    await act(async () => {
      await import('./main');
    });
    expect(await screen.findByRole('heading', { name: 'Provider settings' })).toBeInTheDocument();
    expect(screen.getByRole('textbox', { name: 'Project ID' })).toHaveValue('');
    const login = screen.getByRole('button', { name: 'Sign in' }).closest('form');
    expect(login).toHaveAttribute('action', '/auth/login');
    expect(login).toHaveAttribute('method', 'post');
    expect(createFakeBackend).not.toHaveBeenCalled();
  } finally {
    const root = mount.mock.results[0];
    if (root?.type === 'return') act(() => root.value.unmount());
    mount.mockRestore();
    element.remove();
    window.history.replaceState(null, '', '/');
  }
});
