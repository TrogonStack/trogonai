import { screen, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';

import { renderApp } from '@/test/render-app';

describe('registration form', () => {
  it.each([
    { key: 'crusoe', providerId: 'crusoe', endpoint: 'https://api.inference.crusoecloud.com/v1' },
    {
      key: 'gemini-enterprise',
      providerId: 'google-vertex',
      endpoint:
        'https://us-central1-aiplatform.googleapis.com/v1/projects/straw-hat-platform-staging/locations/us-central1/publishers/google',
      model: 'gemini-2.5-flash',
    },
    { key: 'mistral', providerId: 'mistral', endpoint: 'https://api.mistral.ai/v1' },
    { key: 'ollama-cloud', providerId: 'ollama-cloud', endpoint: 'https://ollama.com/v1' },
    { key: 'openrouter', providerId: 'openrouter', endpoint: 'https://openrouter.ai/api/v1' },
    { key: 'test-harness', providerId: 'test-harness', endpoint: '' },
    { key: 'vercel-ai-gateway', providerId: 'vercel-ai-gateway', endpoint: 'https://ai-gateway.vercel.sh/v1' },
  ])(
    'prefills the $key connection with its reviewed values without inventing credentials',
    async ({ key, providerId, endpoint, model = '' }) => {
      renderApp(`/providers/new?preset=${key}`);
      await screen.findByRole('form', { name: 'Register provider connection' });

      expect(screen.getByLabelText('Provider id')).toHaveValue(providerId);
      expect(screen.getByLabelText(key === 'test-harness' ? 'Deployment endpoint id' : 'Base URL')).toHaveValue(
        endpoint,
      );
      expect(screen.getByLabelText('Model 1 Identifier')).toHaveValue(model);
      if (key === 'test-harness') {
        expect(screen.queryByLabelText('Secret reference')).not.toBeInTheDocument();
      } else {
        expect(screen.getByLabelText('Secret reference')).toHaveValue('');
        expect(screen.queryByLabelText('Secret reference (optional)')).not.toBeInTheDocument();
      }
    },
  );

  it('keeps the default provider order in Browse presets before the additional existing presets', async () => {
    const user = userEvent.setup();
    renderApp('/providers/new');
    await user.click(await screen.findByRole('button', { name: 'Browse presets' }));
    const picker = await screen.findByRole('dialog', { name: 'Start from a preset' });
    const choices = within(within(picker).getByRole('group', { name: 'Start from' })).getAllByRole('button');
    const expected = [
      'Start blank',
      'Anthropic',
      'AWS Bedrock',
      'Crusoe',
      'Gemini Enterprise Agent Platform',
      'Google AI Studio',
      'Mistral AI',
      'Ollama Cloud',
      'OpenAI',
      'OpenRouter',
      'Test Harness',
      'Vercel AI Gateway',
      'Cloudflare AI Gateway',
      'Local deployment',
    ];

    expect(choices).toHaveLength(expected.length);
    expected.forEach((label, index) =>
      expect(within(choices[index]!).getByText(label, { exact: true })).toBeInTheDocument(),
    );
  });

  it('loads a known preset from the URL while keeping its values editable', async () => {
    const user = userEvent.setup();
    renderApp('/providers/new?preset=openai');
    await screen.findByRole('form', { name: 'Register provider connection' });

    const endpoint = screen.getByLabelText('Base URL');
    expect(endpoint).toHaveValue('https://api.openai.com/v1');
    expect(screen.getByLabelText('Provider id')).toHaveValue('openai');
    await user.clear(endpoint);
    await user.type(endpoint, 'https://api.example.com/v1');
    expect(endpoint).toHaveValue('https://api.example.com/v1');
    await user.click(screen.getByRole('button', { name: 'Browse presets' }));
    expect(await screen.findByRole('button', { name: /^OpenAI/ })).toHaveAttribute('aria-pressed', 'true');
  });

  it('ignores unknown preset URLs and starts a custom connection', async () => {
    renderApp('/providers/new?preset=unknown');
    await screen.findByRole('form', { name: 'Register provider connection' });

    expect(screen.getByLabelText('Provider id')).toHaveValue('');
    expect(screen.getByLabelText('Base URL')).toHaveValue('');
    expect(screen.getByText('Start blank')).toBeInTheDocument();
  });

  it('shows field-level errors mirroring the contract invariants and does not submit', async () => {
    const user = userEvent.setup();
    const { client } = renderApp('/providers/new');

    await user.click(await screen.findByRole('button', { name: 'Register connection' }));

    expect(await screen.findByText('Connection id is required.')).toBeInTheDocument();
    expect(await screen.findByText(/fields? needs? attention/)).toBeInTheDocument();
    expect(screen.getByText('Parent node id is required.')).toBeInTheDocument();
    expect(screen.getByText('Provider id is required.')).toBeInTheDocument();
    expect(screen.getByText(/credential-free https URL/)).toBeInTheDocument();
    expect(screen.getByText('Model identifier is required.')).toBeInTheDocument();
    expect(screen.getByText(/Managed offerings require an exact catalog pin/)).toBeInTheDocument();
    expect(screen.getByText('Select at least one protocol.')).toBeInTheDocument();
    expect(screen.getByText('Binding id is required.')).toBeInTheDocument();
    expect(screen.getByText('Secret reference is required.')).toBeInTheDocument();
    expect((await client.list()).some((record) => record.connection.id?.value === '')).toBe(false);
  });

  it('shows the output limit field only when an OpenAI protocol is selected', async () => {
    const user = userEvent.setup();
    renderApp('/providers/new');
    await screen.findByRole('form', { name: 'Register provider connection' });

    expect(screen.queryByLabelText('OpenAI output limit field')).not.toBeInTheDocument();
    await user.click(screen.getByRole('checkbox', { name: 'OpenAI Chat Completions' }));
    expect(screen.getByLabelText('OpenAI output limit field')).toBeInTheDocument();
    await user.click(screen.getByRole('checkbox', { name: 'OpenAI Chat Completions' }));
    expect(screen.queryByLabelText('OpenAI output limit field')).not.toBeInTheDocument();
  });

  it('defaults the authorization scheme from the selected protocols until the user picks one', async () => {
    const user = userEvent.setup();
    renderApp('/providers/new');
    await screen.findByRole('form', { name: 'Register provider connection' });
    const scheme = screen.getByLabelText('Authorization scheme');

    expect(scheme).toHaveDisplayValue('Bearer token');
    await user.click(screen.getByRole('checkbox', { name: 'Gemini generateContent' }));
    expect(scheme).toHaveDisplayValue('x-goog-api-key');
    await user.click(screen.getByRole('checkbox', { name: 'Gemini generateContent' }));
    await user.click(screen.getByRole('checkbox', { name: 'Anthropic Messages' }));
    expect(scheme).toHaveDisplayValue('x-api-key');

    await user.selectOptions(scheme, 'Bearer token');
    await user.click(screen.getByRole('checkbox', { name: 'Anthropic Messages' }));
    await user.click(screen.getByRole('checkbox', { name: 'Gemini generateContent' }));
    expect(scheme).toHaveDisplayValue('Bearer token');
  });

  it('rejects an http base URL and a pasted credential reference', async () => {
    const user = userEvent.setup();
    renderApp('/providers/new');
    await screen.findByRole('form', { name: 'Register provider connection' });

    await user.type(screen.getByLabelText('Base URL'), 'http://api.example.com');
    await user.type(screen.getByLabelText('Secret reference'), 'sk-live-not-a-reference');
    await user.click(screen.getByRole('button', { name: 'Register connection' }));

    expect(await screen.findByText(/credential-free https URL/)).toBeInTheDocument();
    expect(screen.getByText(/Never paste a credential/)).toBeInTheDocument();
  });

  it('registers a connection from a preset and opens its detail page', async () => {
    const user = userEvent.setup();
    const { client } = renderApp('/providers/new');
    await screen.findByRole('form', { name: 'Register provider connection' });

    await user.click(screen.getByRole('button', { name: 'Browse presets' }));
    await user.click(await screen.findByRole('button', { name: /^Cloudflare AI Gateway/ }));
    await user.type(screen.getByLabelText('Connection id'), 'cf-gateway-test');
    await user.type(screen.getByLabelText('Parent node id'), 'platform-team');
    await user.type(screen.getByLabelText('Binding id'), 'cf-gateway-test-key-1');
    await user.type(screen.getByLabelText('Display name'), 'Cloudflare test');
    await user.click(screen.getByRole('button', { name: 'Register connection' }));

    expect(await screen.findByRole('heading', { name: 'Cloudflare test' })).toBeInTheDocument();
    expect(screen.getAllByText('Pending').length).toBeGreaterThan(0);
    const stored = await client.get('cf-gateway-test');
    expect(stored?.revision).toBe(1);
  });

  it('shows a decider fault when the connection id already exists', async () => {
    const user = userEvent.setup();
    renderApp('/providers/new');
    await screen.findByRole('form', { name: 'Register provider connection' });

    await user.click(screen.getByRole('button', { name: 'Browse presets' }));
    await user.click(await screen.findByRole('button', { name: /^Cloudflare AI Gateway/ }));
    await user.type(screen.getByLabelText('Connection id'), 'openai-prod');
    await user.type(screen.getByLabelText('Parent node id'), 'platform-team');
    await user.type(screen.getByLabelText('Binding id'), 'fresh-binding');
    await user.click(screen.getByRole('button', { name: 'Register connection' }));

    expect(await screen.findByText('PROVIDER_CONNECTION_ALREADY_EXISTS')).toBeInTheDocument();
  });
});
