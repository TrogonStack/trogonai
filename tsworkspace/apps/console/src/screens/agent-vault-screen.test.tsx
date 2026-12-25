import { screen, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';

import { seedPlaintext } from '@/features/agent-vault/fake/seed';
import { renderApp } from '@/test/render-app';

describe('agent vault list', () => {
  it('shows the tabs with counts and filters by tab', async () => {
    const user = userEvent.setup();
    renderApp('/agent-vault');

    expect(await screen.findByRole('heading', { name: 'Agent Vault' })).toBeInTheDocument();
    const table = await screen.findByRole('table', { name: 'Vault items' });
    expect(within(table).getByRole('link', { name: /^github\.com$/ })).toBeInTheDocument();

    const tabs = screen.getByRole('tablist', { name: 'Item kinds' });
    expect(within(tabs).getByRole('tab', { name: /^All\s*5$/ })).toBeInTheDocument();
    expect(within(tabs).getByRole('tab', { name: /^Logins\s*2$/ })).toBeInTheDocument();
    expect(within(tabs).getByRole('tab', { name: /^Payments\s*1$/ })).toBeInTheDocument();
    expect(within(tabs).getByRole('tab', { name: /^Contact info\s*1$/ })).toBeInTheDocument();
    expect(within(tabs).getByRole('tab', { name: /^Env secrets\s*1$/ })).toBeInTheDocument();

    await user.click(within(tabs).getByRole('tab', { name: /^Env secrets/ }));
    const filtered = await screen.findByRole('table', { name: 'Vault items' });
    expect(within(filtered).getByRole('link', { name: /OpenAI key/ })).toBeInTheDocument();
    expect(within(filtered).queryByRole('link', { name: /^github\.com$/ })).not.toBeInTheDocument();
  });

  it('searches items', async () => {
    const user = userEvent.setup();
    renderApp('/agent-vault');
    await screen.findByRole('table', { name: 'Vault items' });
    await user.type(screen.getByRole('searchbox', { name: 'Search items' }), 'travel');
    const table = await screen.findByRole('table', { name: 'Vault items' });
    expect(within(table).getAllByRole('link')).toHaveLength(1);
    expect(within(table).getByRole('link', { name: /Travel card/ })).toBeInTheDocument();
  });

  it('never renders seeded secret values', async () => {
    renderApp('/agent-vault');
    await screen.findByRole('table', { name: 'Vault items' });
    for (const value of Object.values(seedPlaintext)) expect(document.body.textContent).not.toContain(value);
  });

  it('adds an environment secret and clears the value', async () => {
    const user = userEvent.setup();
    renderApp('/agent-vault');
    await screen.findByRole('table', { name: 'Vault items' });

    await user.click(screen.getByRole('button', { name: /Add item/ }));
    await user.click(await screen.findByRole('menuitem', { name: 'Environment secret' }));
    const dialog = await screen.findByRole('dialog', { name: 'Add environment secret' });
    await user.type(within(dialog).getByLabelText('Variable name'), 'STRIPE_KEY');
    await user.type(within(dialog).getByLabelText('Label (optional)'), 'Stripe key');
    await user.type(within(dialog).getByLabelText('Secret value'), 'whsec-typed-plaintext');
    await user.click(within(dialog).getByRole('button', { name: 'Add secret' }));

    expect(await screen.findByRole('link', { name: /Stripe key/ })).toBeInTheDocument();
    expect(document.body.textContent).not.toContain('whsec-typed-plaintext');
  });

  it('shows the validation error for a login without a website', async () => {
    const user = userEvent.setup();
    renderApp('/agent-vault');
    await screen.findByRole('table', { name: 'Vault items' });
    await user.click(screen.getByRole('button', { name: /Add item/ }));
    await user.click(await screen.findByRole('menuitem', { name: 'Login' }));
    const dialog = await screen.findByRole('dialog', { name: 'Add login' });
    await user.click(within(dialog).getByRole('button', { name: 'Add login' }));
    expect(await within(dialog).findByText('A login needs at least one website.')).toBeInTheDocument();
  });
});
