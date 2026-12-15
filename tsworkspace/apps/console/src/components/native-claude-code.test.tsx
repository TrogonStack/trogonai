import { render, screen } from '@testing-library/react';
import { userEvent } from '@testing-library/user-event';
import { afterEach, expect, it, vi } from 'vitest';

import { NativeClaudeCode } from './native-claude-code';
import { OnboardingDialog } from './onboarding-dialog';

afterEach(() => {
  vi.unstubAllEnvs();
  vi.unstubAllGlobals();
  window.history.replaceState(null, '', '/');
});

it('opens only a local terminal and offers first-run steps without sending account or prompt data', async () => {
  const user = userEvent.setup();
  const request = vi.fn();
  vi.stubGlobal('fetch', request);
  window.history.replaceState(null, '', '/provider-settings?project=sample&q=test&repo=other/repo');
  render(<NativeClaudeCode />);
  const launch = screen.getByRole('link', { name: 'Open Claude Code' });
  expect(launch).toHaveAttribute('href', 'claude-cli://open');
  expect(launch).toHaveAttribute('rel', 'noreferrer');
  launch.addEventListener('click', (event) => event.preventDefault());
  await user.click(launch);
  expect(screen.queryByRole('status')).not.toBeInTheDocument();
  expect(screen.queryByRole('textbox')).not.toBeInTheDocument();
  await user.click(screen.getByText('First time or link not working?'));
  expect(screen.getByText('claude')).toBeVisible();
  expect(screen.getByText('/help')).toBeVisible();
  expect(screen.getByRole('link', { name: 'Install Claude Code' })).toHaveAttribute(
    'href',
    'https://code.claude.com/docs/en/setup',
  );
  expect(request).not.toHaveBeenCalled();
});

it('separates the local subscription launcher from provider enrollment and proxy setup', async () => {
  vi.stubEnv('MODE', 'development');
  const user = userEvent.setup();
  render(<OnboardingDialog />);
  await user.click(screen.getByRole('button', { name: 'Continue' }));
  expect(screen.getByRole('link', { name: 'Open Claude Code' })).toHaveAttribute('href', 'claude-cli://open');
  expect(screen.queryByRole('button', { name: /Anthropic.*Subscription/i })).not.toBeInTheDocument();
  expect(screen.getByRole('textbox', { name: 'Anthropic API key' })).toBeInTheDocument();

  await user.click(screen.getByRole('button', { name: 'Continue' }));
  await user.click(screen.getByRole('button', { name: 'Claude Code' }));
  expect(screen.getByRole('link', { name: 'Open Claude Code' })).toHaveAttribute('href', 'claude-cli://open');
  expect(screen.getByText(/subscription stays separate/)).toBeInTheDocument();
  expect(screen.queryByText(/BASE_URL|Verify the request/)).not.toBeInTheDocument();
  expect(screen.getByText(/claude mcp add/)).not.toBeVisible();
  await user.click(screen.getByText('Optional TrogonAI tools for Claude Code'));
  expect(screen.getByText(/claude mcp add/)).toBeVisible();
  await user.click(screen.getByRole('button', { name: 'Codex' }));
  expect(screen.queryByRole('link', { name: 'Open Claude Code' })).not.toBeInTheDocument();
  expect(screen.getByText('Open config.toml')).toBeInTheDocument();
});
