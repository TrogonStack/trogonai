import { render, screen } from '@testing-library/react';
import { userEvent } from '@testing-library/user-event';
import { afterEach, expect, it, vi } from 'vitest';

import { ClaudeCliSetup } from './claude-cli-setup';
import { OnboardingDialog } from './onboarding-dialog';

const relay = 'trogon-provider-gateway serve-claude --port 8318';
const login = 'claude auth login --claudeai';
const status = 'claude auth status --text';
const client = 'ANTHROPIC_BASE_URL=http://127.0.0.1:8318 claude';

afterEach(() => {
  vi.unstubAllEnvs();
  vi.unstubAllGlobals();
  window.history.replaceState(null, '', '/');
});

it('keeps sign-in, status and relay use on the selected profile without launching a client', async () => {
  const user = userEvent.setup();
  const request = vi.fn();
  vi.stubGlobal('fetch', request);
  window.history.replaceState(null, '', '/provider-settings?host=other.example&port=1234&slot=sample');
  render(<ClaudeCliSetup />);
  expect(screen.getByRole('heading', { name: 'Claude subscription' })).toBeVisible();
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
  const copyProfile = async (prefix = '') => {
    await copy('Claude sign-in command', prefix + login);
    await copy('Claude status command', prefix + status);
    await copy('Claude Code command', prefix + client);
  };
  await copy('relay command', relay);
  await copyProfile();
  const named = screen.getByRole('checkbox', { name: 'Use a named Claude profile' });
  await user.click(named);
  await copyProfile('CLAUDE_CONFIG_DIR="$HOME/.claude-work" ');
  const name = screen.getByRole('textbox', { name: 'Profile name' });
  await user.clear(name);
  await user.type(name, 'other-2_test');
  await copyProfile('CLAUDE_CONFIG_DIR="$HOME/.claude-other-2_test" ');
  expect(screen.getByText(relay)).toBeVisible();
  await user.click(named);
  await copyProfile();
  expect(request).not.toHaveBeenCalled();
});

it('hides stale commands while editing an invalid profile and never falls back to the default', async () => {
  const user = userEvent.setup();
  render(<ClaudeCliSetup />);
  await user.click(screen.getByRole('checkbox', { name: 'Use a named Claude profile' }));
  const name = screen.getByRole('textbox', { name: 'Profile name' });
  for (const value of ['', '../work', 'Work', 'work space', 'work";exit', 'work$(id)', 'w'.repeat(49)]) {
    await user.clear(name);
    if (value) await user.paste(value);
    expect(name).toBeInvalid();
    expect(screen.getByRole('alert')).toBeVisible();
    expect(screen.queryByRole('button', { name: /Copy/ })).not.toBeInTheDocument();
    expect(screen.queryByText(/claude auth|ANTHROPIC_BASE_URL/)).not.toBeInTheDocument();
  }
  await user.clear(name);
  await user.type(name, 'home');
  expect(screen.getByText('CLAUDE_CONFIG_DIR="$HOME/.claude-home" ' + login)).toBeVisible();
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
