import { fireEvent, render, screen } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';

import { withFeatures } from '@/test/dashboard-capabilities';

import AccountLauncher from './account-launcher';
import { consoleOrigin } from './settings-destination';

afterEach(() => {
  vi.unstubAllEnvs();
  window.history.replaceState(null, '', '/');
});

it('keeps the signed-in session on the current Console and ignores query destinations', () => {
  vi.stubEnv('VITE_PROVIDER_CONSOLE_ORIGIN', '');
  window.history.replaceState(null, '', '/setup?view=personal&origin=https://other.test');
  render(withFeatures(<AccountLauncher />, 'gateway'));
  expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
  expect(screen.queryByLabelText('Callback URL')).not.toBeInTheDocument();
  expect(screen.getByRole('link', { name: 'Dashboard' })).toHaveAttribute('href', '/gateway');
  expect(screen.getByRole('link', { name: 'local Provider Settings' })).toHaveAttribute(
    'href',
    '/provider-settings?view=personal',
  );
  expect(document.querySelector('a[href^="https://other.test"]')).toBeNull();
});

it('links to personal OAuth and project settings on the entered HTTPS origin', () => {
  vi.stubEnv('VITE_PROVIDER_CONSOLE_ORIGIN', '');
  render(withFeatures(<AccountLauncher />, 'gateway'));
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
