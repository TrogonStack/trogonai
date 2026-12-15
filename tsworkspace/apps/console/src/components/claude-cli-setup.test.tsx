import { render, screen } from '@testing-library/react';
import { userEvent } from '@testing-library/user-event';
import { afterEach, expect, it, vi } from 'vitest';

import { ClaudeCliSetup } from './claude-cli-setup';
import { OnboardingDialog } from './onboarding-dialog';

const relay = 'trogon-provider-gateway serve-claude --port 8318';
const client = 'ANTHROPIC_BASE_URL=http://127.0.0.1:8318 claude';

afterEach(() => {
  vi.unstubAllEnvs();
  vi.unstubAllGlobals();
  window.history.replaceState(null, '', '/');
});

it('copies only the fixed local setup commands without opening a client or probing the relay', async () => {
  const user = userEvent.setup();
  const request = vi.fn();
  vi.stubGlobal('fetch', request);
  window.history.replaceState(null, '', '/provider-settings?host=other.example&port=1234&slot=sample');
  render(<ClaudeCliSetup />);
  expect(screen.getByRole('link', { name: 'Claude subscription guide' })).toHaveAttribute(
    'href',
    'https://code.claude.com/docs/en/llm-gateway#subscriptions-and-gateways',
  );
  expect(screen.getAllByRole('link')).toHaveLength(1);
  expect(screen.queryByRole('status')).not.toBeInTheDocument();
  expect(screen.queryByRole('textbox')).not.toBeInTheDocument();
  expect(screen.getByText(relay)).toBeVisible();
  expect(screen.getByText(client)).toBeVisible();

  const copy = async (label: string, command: string) => {
    await user.click(screen.getByRole('button', { name: `Copy ${label}` }));
    expect(await navigator.clipboard.readText()).toBe(command);
  };
  await copy('relay command', relay);
  await copy('Claude Code command', client);
  await user.click(screen.getByText('Use a different Claude account'));
  await copy('work profile sign-in command', 'CLAUDE_CONFIG_DIR="$HOME/.claude-work" claude');
  await copy('work profile relay command', `CLAUDE_CONFIG_DIR="$HOME/.claude-work" ${client}`);
  expect(request).not.toHaveBeenCalled();
});

it('keeps CLI routing independent of provider enrollment and optional MCP tools', async () => {
  vi.stubEnv('MODE', 'development');
  const user = userEvent.setup();
  render(<OnboardingDialog />);
  await user.click(screen.getByRole('button', { name: 'Continue' }));
  expect(screen.getByText(client)).toBeVisible();
  expect(screen.queryByRole('button', { name: /Anthropic.*Subscription/i })).not.toBeInTheDocument();
  expect(screen.getByRole('textbox', { name: 'Anthropic API key' })).toBeInTheDocument();

  await user.click(screen.getByRole('button', { name: 'Continue' }));
  await user.click(screen.getByRole('button', { name: 'Claude Code' }));
  expect(screen.getByText(relay)).toBeVisible();
  expect(screen.getByText(client)).toBeVisible();
  expect(screen.getByText(/claude mcp add/)).not.toBeVisible();
  await user.click(screen.getByText('Optional TrogonAI tools for Claude Code'));
  expect(screen.getByText(/claude mcp add/)).toBeVisible();
  await user.click(screen.getByRole('button', { name: 'Codex' }));
  expect(screen.queryByText(client)).not.toBeInTheDocument();
  expect(screen.getByText('Open config.toml')).toBeInTheDocument();
});
