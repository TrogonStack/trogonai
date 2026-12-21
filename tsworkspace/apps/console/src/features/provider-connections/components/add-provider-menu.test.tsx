import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';

import { renderApp } from '@/test/render-app';

describe('add provider picker', () => {
  it('offers the default providers in the requested order, followed by custom setup', async () => {
    const user = userEvent.setup();
    renderApp('/providers');
    await user.click(await screen.findByRole('button', { name: 'Add provider' }));
    const picker = await screen.findByRole('dialog', { name: 'Choose a provider' });
    const links = within(picker).getAllByRole('link');
    const expected = [
      ['Anthropic', 'anthropic'],
      ['AWS Bedrock', 'bedrock'],
      ['Crusoe', 'crusoe'],
      ['Gemini Enterprise Agent Platform', 'gemini-enterprise'],
      ['Google AI Studio', 'gemini'],
      ['Mistral AI', 'mistral'],
      ['Ollama Cloud', 'ollama-cloud'],
      ['OpenAI', 'openai'],
      ['OpenRouter', 'openrouter'],
      ['Test Harness', 'test-harness'],
      ['Vercel AI Gateway', 'vercel-ai-gateway'],
      ['Custom Provider', undefined],
    ];

    expect(links).toHaveLength(expected.length);
    expected.forEach(([label, key], index) => {
      expect(within(links[index]!).getByText(label!, { exact: true })).toBeInTheDocument();
      expect(links[index]).toHaveAttribute('href', key ? `/providers/new?preset=${key}` : '/providers/new');
    });
    expect(within(picker).getByText('Configure your Google Cloud project and location endpoint')).toBeInTheDocument();
    expect(within(picker).getByText('Configure your deployment test endpoint')).toBeInTheDocument();
  });

  it('opens a searchable catalog with endpoint hints and a custom provider action', async () => {
    const user = userEvent.setup();
    renderApp('/providers');
    await user.click(await screen.findByRole('button', { name: 'Add provider' }));

    const picker = await screen.findByRole('dialog', { name: 'Choose a provider' });
    expect(within(picker).getByRole('link', { name: /^OpenAI/ })).toHaveAttribute(
      'href',
      '/providers/new?preset=openai',
    );
    expect(within(picker).getByText('api.anthropic.com')).toBeInTheDocument();
    expect(within(picker).getByRole('link', { name: /^Custom Provider/ })).toHaveAttribute('href', '/providers/new');
    await waitFor(() => expect(within(picker).getByRole('textbox', { name: 'Search provider presets' })).toHaveFocus());
  });

  it('searches providers and endpoints, and keeps custom setup available with no matches', async () => {
    const user = userEvent.setup();
    renderApp('/providers');
    await user.click(await screen.findByRole('button', { name: 'Add provider' }));
    const picker = await screen.findByRole('dialog', { name: 'Choose a provider' });
    const search = within(picker).getByRole('textbox', { name: 'Search provider presets' });

    await user.type(search, 'generativelanguage');
    expect(within(picker).getByRole('link', { name: /^Google AI Studio/ })).toBeInTheDocument();
    expect(within(picker).queryByRole('link', { name: /^OpenAI/ })).not.toBeInTheDocument();
    await user.clear(search);
    await user.type(search, 'unlisted-provider');
    expect(within(picker).getByText('No presets found')).toBeInTheDocument();
    expect(within(picker).getByRole('link', { name: /^Custom Provider/ })).toBeInTheDocument();
    await user.click(within(picker).getByRole('button', { name: 'Clear search' }));
    expect(within(picker).getByRole('link', { name: /^OpenAI/ })).toBeInTheDocument();
    expect(search).toHaveFocus();
  });

  it('prefills registration from the selected provider', async () => {
    const user = userEvent.setup();
    renderApp('/providers');
    await user.click(await screen.findByRole('button', { name: 'Add provider' }));
    const picker = await screen.findByRole('dialog', { name: 'Choose a provider' });
    await user.click(within(picker).getByRole('link', { name: /^Anthropic/ }));

    await screen.findByRole('form', { name: 'Register provider connection' });
    expect(screen.getByLabelText('Provider id')).toHaveValue('anthropic');
    expect(screen.getByLabelText('Base URL')).toHaveValue('https://api.anthropic.com');
    expect(screen.getByRole('checkbox', { name: 'Anthropic Messages' })).toBeChecked();
    expect(screen.queryByRole('dialog', { name: 'Choose a provider' })).not.toBeInTheDocument();
  });

  it('supports keyboard provider selection and returns focus after closing', async () => {
    const user = userEvent.setup();
    renderApp('/providers');
    const trigger = await screen.findByRole('button', { name: 'Add provider' });
    await user.click(trigger);
    const picker = await screen.findByRole('dialog', { name: 'Choose a provider' });
    const search = within(picker).getByRole('textbox', { name: 'Search provider presets' });
    await user.click(search);
    await user.keyboard('{ArrowDown}');
    expect(within(picker).getByRole('link', { name: /^Anthropic/ })).toHaveFocus();
    await user.keyboard('{ArrowDown}');
    expect(within(picker).getByRole('link', { name: /^AWS Bedrock/ })).toHaveFocus();
    await user.keyboard('{Escape}');
    await waitFor(() => expect(screen.queryByRole('dialog', { name: 'Choose a provider' })).not.toBeInTheDocument());
    expect(trigger).toHaveFocus();
  });
});
