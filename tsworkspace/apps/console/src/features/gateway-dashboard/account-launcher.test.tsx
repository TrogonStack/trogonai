import { fireEvent, render, screen } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';

import AccountLauncher from './account-launcher';
import { consoleOrigin } from './settings-destination';

afterEach(() => {
  vi.unstubAllEnvs();
  window.history.replaceState(null, '', '/');
});

it('shows the sign-in prerequisite without collecting a callback on a development origin', () => {
  vi.stubEnv('VITE_PROVIDER_CONSOLE_ORIGIN', '');
  window.history.replaceState(null, '', '/provider-settings?view=personal');
  render(<AccountLauncher />);
  expect(screen.getByRole('dialog', { name: 'Provider OAuth' })).toBeVisible();
  expect(screen.getByText('Sign-in service required')).toBeVisible();
  expect(screen.queryByLabelText('Callback URL')).not.toBeInTheDocument();
  fireEvent.click(screen.getByRole('button', { name: 'View setup' }));
  expect(screen.getByRole('link', { name: 'Dashboard' })).toBeVisible();
});

it('links to personal OAuth and project settings on the entered HTTPS origin', () => {
  vi.stubEnv('VITE_PROVIDER_CONSOLE_ORIGIN', '');
  render(<AccountLauncher />);
  fireEvent.click(screen.getByText('Use an existing Console'));
  const input = screen.getByRole('textbox', { name: 'TrogonAI Console address' });
  fireEvent.change(input, { target: { value: 'https://console.example.com/' } });
  expect(screen.getByRole('link', { name: 'Connect account' })).toHaveAttribute(
    'href',
    'https://console.example.com/provider-settings?view=personal',
  );
  expect(screen.getByRole('link', { name: 'Project credentials' })).toHaveAttribute(
    'href',
    'https://console.example.com/provider-settings',
  );
  fireEvent.change(input, { target: { value: 'https://console.example.com/auth/callback' } });
  expect(screen.getByRole('alert')).toBeVisible();
  expect(screen.queryByRole('link', { name: 'Connect account' })).not.toBeInTheDocument();
});

it.each([
  'http://localhost',
  '//other.test',
  'https://user@console.test',
  'https://console.test?',
  'https://console.test/#a',
  'https://console.test/../',
  'other',
])('rejects an invalid Console origin %s', (value) => {
  expect(consoleOrigin(value)).toBeUndefined();
});

it('directs local users to the Compose demo in their saved Chrome profile', () => {
  vi.stubEnv('VITE_PROVIDER_CONSOLE_ORIGIN', '');
  render(<AccountLauncher />);
  fireEvent.click(screen.getByText('Set up local sign-in'));
  expect(screen.getByText('mise run provider-demo:up')).toBeVisible();
  expect(screen.getByText('mise run provider-demo:open').parentElement).toHaveTextContent('saved Chrome profile');
  expect(screen.getByRole('link', { name: 'local Provider Settings' })).toHaveAttribute(
    'href',
    'https://localhost:8444/provider-settings?view=personal',
  );
  expect(screen.queryByText(/pnpm run serve:/)).not.toBeInTheDocument();
});
