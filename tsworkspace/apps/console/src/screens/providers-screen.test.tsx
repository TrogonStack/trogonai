import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';

import { createFakeBackend } from '@/fake-backend';
import { renderApp } from '@/test/render-app';

describe('providers list', () => {
  it('renders the seeded connections with lifecycle, scope and binding summary', async () => {
    renderApp('/providers');

    const table = await screen.findByRole('table');
    expect(await within(table).findByText('OpenAI production')).toBeInTheDocument();
    expect(within(table).getByText('openai-prod')).toBeInTheDocument();
    expect(within(table).getByText('api.openai.com')).toHaveAttribute('title', 'https://api.openai.com/v1');
    expect(within(table).getAllByText('Active').length).toBeGreaterThan(0);
    expect(within(table).getAllByText('Revoked').length).toBeGreaterThan(0);
    expect(within(table).getAllByText('Pending').length).toBeGreaterThan(0);
    expect(within(table).getByText('local · ollama-local')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Add provider' })).toBeInTheDocument();
    expect(
      within(screen.getByRole('navigation', { name: 'Primary' })).getByRole('link', { name: /^Providers/ }),
    ).toBeInTheDocument();
  });

  it('filters by lifecycle and search', async () => {
    const user = userEvent.setup();
    renderApp('/providers');
    const table = await screen.findByRole('table');
    await within(table).findByText('OpenAI production');

    await user.click(screen.getByRole('combobox', { name: 'Filter connections' }));
    await user.click(await screen.findByRole('option', { name: 'Status' }));
    await user.click(await screen.findByRole('option', { name: /Revoked/ }));
    await waitFor(() => expect(within(table).queryByText('OpenAI production')).not.toBeInTheDocument());
    expect(within(table).getByText('gemini-legacy')).toBeInTheDocument();

    await user.click(screen.getByRole('button', { name: 'Clear all filters' }));
    await user.type(screen.getByRole('combobox', { name: 'Filter connections' }), 'ollama{Enter}');
    await waitFor(() => expect(within(table).queryByText('OpenAI production')).not.toBeInTheDocument());
    expect(within(table).getByText('ollama-local')).toBeInTheDocument();
  });

  it('redirects the home route to the providers list', async () => {
    renderApp('/');
    expect(await screen.findByRole('heading', { name: 'Provider connections' })).toBeInTheDocument();
  });

  it('summarises the fleet in the stat cards', async () => {
    renderApp('/providers');
    const summary = await screen.findByRole('group', { name: 'Connection summary' });
    expect(within(summary).getByText('Pending validation')).toBeInTheDocument();
    expect(within(summary).getByText('Draining bindings')).toBeInTheDocument();
  });

  it('expands connection details and models with a keyboard accessible control', async () => {
    const user = userEvent.setup();
    renderApp('/providers');
    const toggle = await screen.findByRole('button', { name: 'Details for OpenAI production' });
    expect(toggle).toHaveAttribute('aria-expanded', 'false');
    expect(screen.queryByRole('region', { name: 'Details for OpenAI production' })).not.toBeInTheDocument();

    toggle.focus();
    await user.keyboard('{Enter}');

    expect(toggle).toHaveAttribute('aria-expanded', 'true');
    const details = screen.getByRole('region', { name: 'Details for OpenAI production' });
    expect(details).toHaveAttribute('id', toggle.getAttribute('aria-controls'));
    expect(within(details).getByText('https://api.openai.com/v1')).toBeInTheDocument();
    expect(within(details).getByText('Stored API key (Bearer token)')).toBeInTheDocument();
    expect(within(details).getByText('OpenAI Responses')).toBeInTheDocument();
    expect(within(details).getByText('gpt-4.1-mini')).toBeInTheDocument();
    expect(within(details).getByText('Enabled · preference +20')).toBeInTheDocument();
    expect(within(details).getByRole('link', { name: 'Manage connection' })).toHaveAttribute(
      'href',
      '/providers/openai-prod',
    );

    await user.keyboard(' ');
    expect(toggle).toHaveAttribute('aria-expanded', 'false');
    expect(screen.queryByRole('region', { name: 'Details for OpenAI production' })).not.toBeInTheDocument();
  });

  it('opens models inline and searches model identifiers', async () => {
    const user = userEvent.setup();
    renderApp('/providers');
    await user.click(await screen.findByRole('button', { name: 'Show models for OpenAI production' }));
    expect(
      within(screen.getByRole('region', { name: 'Details for OpenAI production' })).getByText('gpt-4.1-mini'),
    ).toBeInTheDocument();
    await user.type(screen.getByRole('combobox', { name: 'Filter connections' }), 'gpt-4.1-mini{Enter}');
    expect(screen.getByText('OpenAI production')).toBeInTheDocument();
    expect(screen.queryByText('Anthropic evaluation')).not.toBeInTheDocument();
  });

  it('offers a clear reset when no providers match filters', async () => {
    const user = userEvent.setup();
    renderApp('/providers');
    await screen.findByRole('table');
    await user.type(screen.getByRole('combobox', { name: 'Filter connections' }), 'missing-provider{Enter}');
    expect(await screen.findByRole('heading', { name: 'No matching providers' })).toBeInTheDocument();
    expect(screen.queryByRole('heading', { name: 'Connect your first provider' })).not.toBeInTheDocument();
    await user.click(screen.getByRole('button', { name: 'Clear filters' }));
    expect(await screen.findByText('OpenAI production')).toBeInTheDocument();
  });

  it('preserves expanded connection identity when sorting and filtering', async () => {
    const user = userEvent.setup();
    renderApp('/providers');
    await user.click(await screen.findByRole('button', { name: 'Details for OpenAI production' }));
    const sort = screen.getByRole('button', { name: 'Connection' });
    await user.click(sort);
    expect(screen.getByRole('columnheader', { name: 'Connection' })).toHaveAttribute('aria-sort', 'ascending');
    expect(screen.getByRole('region', { name: 'Details for OpenAI production' })).toBeInTheDocument();
    await user.type(screen.getByRole('combobox', { name: 'Filter connections' }), 'anthropic{Enter}');
    expect(screen.getByRole('button', { name: 'Details for Anthropic evaluation' })).toHaveAttribute(
      'aria-expanded',
      'false',
    );
    expect(screen.queryByRole('region', { name: 'Details for OpenAI production' })).not.toBeInTheDocument();
    await user.click(screen.getByRole('button', { name: 'Clear all filters' }));
    expect(screen.getByRole('region', { name: 'Details for OpenAI production' })).toBeInTheDocument();
  });

  it('offers provider setup for an empty account', async () => {
    const user = userEvent.setup();
    renderApp('/providers', createFakeBackend({ latencyMs: 0, seeded: false }));
    const empty = await screen.findByRole('region', { name: 'Connect your first provider' });
    expect(within(empty).getByRole('heading', { name: 'Connect your first provider' })).toBeInTheDocument();
    expect(screen.queryByRole('combobox', { name: 'Filter connections' })).not.toBeInTheDocument();
    expect(screen.queryByRole('group', { name: 'Connection summary' })).not.toBeInTheDocument();
    await user.click(within(empty).getByRole('button', { name: 'Add provider' }));
    expect(await screen.findByRole('link', { name: /Custom Provider/ })).toBeInTheDocument();
  });
});
