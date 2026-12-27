import { screen } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { renderApp } from '@/test/render-app';

import { AgentVaultFault, AgentVaultServiceError } from '../domain/faults';
import { InMemoryAgentVaultClient } from '../fake/in-memory-client';

afterEach(() => vi.restoreAllMocks());

describe('agent vault identity notice', () => {
  it('names the signed-in person', async () => {
    renderApp('/agent-vault');
    expect(await screen.findByTestId('agent-vault-identity')).toHaveTextContent(/^Signed in as \S+$/);
    expect(screen.queryByText(/local development override/)).not.toBeInTheDocument();
  });

  it('says so when the person is a local development override', async () => {
    vi.spyOn(InMemoryAgentVaultClient.prototype, 'whoAmI').mockResolvedValue({
      principalId: 'dev',
      source: 'local-override',
    });
    renderApp('/agent-vault');
    expect(await screen.findByTestId('agent-vault-identity')).toHaveTextContent(
      'Signed in as dev (local development override)',
    );
  });

  it('shows the signed-out state', async () => {
    vi.spyOn(InMemoryAgentVaultClient.prototype, 'whoAmI').mockRejectedValue(new AgentVaultFault('SIGNED_OUT'));
    renderApp('/agent-vault');
    expect(await screen.findByTestId('agent-vault-signed-out')).toHaveTextContent('You are signed out');
    expect(screen.queryByTestId('agent-vault-identity')).not.toBeInTheDocument();
  });

  it('leaves other failures to the screens', async () => {
    vi.spyOn(InMemoryAgentVaultClient.prototype, 'whoAmI').mockRejectedValue(
      new AgentVaultServiceError('SERVICE_UNAVAILABLE', 'down'),
    );
    renderApp('/agent-vault');
    await screen.findByRole('heading', { name: 'Agent Vault' });
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(screen.queryByTestId('agent-vault-signed-out')).not.toBeInTheDocument();
    expect(screen.queryByTestId('agent-vault-identity')).not.toBeInTheDocument();
  });
});
