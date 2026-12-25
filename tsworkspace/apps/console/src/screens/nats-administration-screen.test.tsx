import { screen, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';

import { createFakeBackend } from '@/fake-backend';
import { populateNatsAdministrationInventory } from '@/features/nats-administration/fake';
import { renderApp } from '@/test/render-app';

describe('NATS Administration', () => {
  it('presents the read-only environment and resource inventory without credential material', async () => {
    renderApp('/nats-administration', undefined, ['nats-administration']);

    expect(await screen.findByRole('heading', { name: 'NATS Administration' })).toBeInTheDocument();
    expect(screen.getByText('Read only')).toBeInTheDocument();
    const nav = screen.getByRole('navigation', { name: 'Primary' });
    expect(within(nav).getByRole('link', { name: 'NATS Administration' })).toHaveAttribute(
      'href',
      '/nats-administration?environmentId=production',
    );

    const health = await screen.findByRole('region', { name: 'Environment health' });
    expect(within(health).getByText('production')).toBeInTheDocument();
    expect(within(health).getByText('Primary NATS server')).toBeInTheDocument();
    expect(within(health).getByText('healthy')).toBeInTheDocument();
    expect(within(health).getByText(/JetStream on/)).toBeInTheDocument();

    const table = await screen.findByRole('table', { name: 'NATS inventory' });
    for (const name of [
      'Main operator',
      'Platform account',
      'Console reader',
      'Console credential',
      'Platform events',
      'Event archiver',
      'Platform settings',
      'Artifact store',
      'Edge leaf node',
    ]) {
      expect(within(table).getByText(name)).toBeInTheDocument();
    }
    expect(within(table).getByText('nats://<redacted>@nats-secondary.internal:4222')).toBeInTheDocument();
    expect(within(table).getByText('72 messages · history 10')).toBeInTheDocument();
    expect(within(table).getByText('46 messages · 18 MiB')).toBeInTheDocument();
    expect(screen.queryByText(/operator:credential/)).not.toBeInTheDocument();
    expect(screen.getAllByText('Redacted').length).toBeGreaterThan(0);
    expect(screen.getAllByText(/seed|jwt|token/).length).toBeGreaterThan(0);
    expect(screen.getByText('Timed out')).toBeInTheDocument();
    expect(screen.getAllByText(/^Stale since /).length).toBeGreaterThan(0);
    expect(screen.getByText(/resources are stale or unavailable/)).toBeInTheDocument();
  });

  it('filters inventory by section and search', async () => {
    const user = userEvent.setup();
    renderApp('/nats-administration', undefined, ['nats-administration']);

    await screen.findByRole('table', { name: 'NATS inventory' });
    await user.click(screen.getByRole('button', { name: /JetStream/ }));
    let table = screen.getByRole('table', { name: 'NATS inventory' });
    expect(within(table).getByText('Platform events')).toBeInTheDocument();
    expect(within(table).getByText('Event archiver')).toBeInTheDocument();
    expect(within(table).queryByText('Main operator')).not.toBeInTheDocument();

    await user.click(screen.getByRole('button', { name: /Leaf/ }));
    table = screen.getByRole('table', { name: 'NATS inventory' });
    expect(within(table).getByText('Edge leaf node')).toBeInTheDocument();
    expect(within(table).queryByText('Platform events')).not.toBeInTheDocument();

    await user.click(screen.getByRole('button', { name: /All/ }));
    await user.type(screen.getByLabelText('Search NATS inventory'), 'artifact');
    table = screen.getByRole('table', { name: 'NATS inventory' });
    expect(within(table).getByText('Artifact store')).toBeInTheDocument();
    expect(within(table).queryByText('Main operator')).not.toBeInTheDocument();

    await user.clear(screen.getByLabelText('Search NATS inventory'));
    await user.type(screen.getByLabelText('Search NATS inventory'), 'stale');
    table = screen.getByRole('table', { name: 'NATS inventory' });
    expect(within(table).getByText('Platform account')).toBeInTheDocument();
    expect(within(table).getByText('Platform settings')).toBeInTheDocument();
    expect(within(table).queryByText('Main operator')).not.toBeInTheDocument();
  });

  it('shows an explicit empty inventory state', async () => {
    const inventory = populateNatsAdministrationInventory();
    const backend = createFakeBackend({ natsAdministration: { inventory: { ...inventory, resources: [] } } });
    renderApp('/nats-administration', backend, ['nats-administration']);

    expect(await screen.findByText('No NATS inventory yet')).toBeInTheDocument();
    expect(screen.getByText('0 of 0 resources')).toBeInTheDocument();
    expect(screen.queryByRole('table', { name: 'NATS inventory' })).not.toBeInTheDocument();
  });

  it('identifies an unavailable section even when it returned no rows', async () => {
    const source = populateNatsAdministrationInventory();
    const inventory = {
      ...source,
      resources: [],
      sections: source.sections.map((section) =>
        section.kind === 'streams'
          ? { ...section, state: 'unavailable' as const, reason: 'connection' as const }
          : section,
      ),
    };
    const backend = createFakeBackend({ natsAdministration: { inventory } });
    renderApp('/nats-administration', backend, ['nats-administration']);

    expect(await screen.findByText('No NATS inventory yet')).toBeInTheDocument();
    expect(screen.getAllByText(/Sections needing attention:.*Streams.*connection/).length).toBeGreaterThan(0);
    expect(screen.getByText('0 of 0 resources')).toBeInTheDocument();
  });

  it('shows an authorization-denied state without inventory', async () => {
    const backend = createFakeBackend({
      natsAdministration: { authorization: { kind: 'denied', reason: 'forbidden' } },
    });
    renderApp('/nats-administration', backend, ['nats-administration']);

    const alert = await screen.findByRole('alert');
    expect(alert).toHaveTextContent('This Console principal is not allowed to read NATS inventory.');
    expect(within(alert).getByText('FORBIDDEN')).toBeInTheDocument();
    expect(screen.queryByRole('table', { name: 'NATS inventory' })).not.toBeInTheDocument();
  });

  it('keeps the route disabled until the Console publishes the capability', async () => {
    const backend = createFakeBackend();
    const loadInventory = vi.spyOn(backend.natsAdministration, 'loadInventory');
    renderApp('/nats-administration', backend);

    expect(await screen.findByRole('alert')).toHaveTextContent('NATS Administration is not enabled');
    expect(loadInventory).not.toHaveBeenCalled();
  });

  it('shows a loading state before the read completes', async () => {
    const backend = createFakeBackend();
    vi.spyOn(backend.natsAdministration, 'loadInventory').mockReturnValue(new Promise(() => undefined));
    renderApp('/nats-administration', backend, ['nats-administration']);

    expect((await screen.findAllByText('Loading NATS inventory')).length).toBeGreaterThan(0);
    expect(screen.queryByRole('table', { name: 'NATS inventory' })).not.toBeInTheDocument();
  });
});
