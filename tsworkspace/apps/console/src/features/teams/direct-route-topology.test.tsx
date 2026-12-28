import { render, screen, within } from '@testing-library/react';
import { expect, it } from 'vitest';

import { authorizedDirectedRoutes, DirectRouteTopology, MAX_VISIBLE_AUTHORIZED_ROUTES } from './direct-route-topology';

it('derives every directed mesh pair from current membership only', () => {
  expect(authorizedDirectedRoutes('mesh', '', ['agent:sage', 'agent:quinn', 'agent:remy']).visible).toEqual([
    { from: 'agent:quinn', to: 'agent:remy' },
    { from: 'agent:quinn', to: 'agent:sage' },
    { from: 'agent:remy', to: 'agent:quinn' },
    { from: 'agent:remy', to: 'agent:sage' },
    { from: 'agent:sage', to: 'agent:quinn' },
    { from: 'agent:sage', to: 'agent:remy' },
  ]);
});

it('keeps only supervisor spokes and drops a removed lead from live pairs', () => {
  expect(
    authorizedDirectedRoutes('supervisor', 'agent:quinn', ['agent:quinn', 'agent:remy', 'agent:sage']).visible,
  ).toEqual([
    { from: 'agent:remy', to: 'agent:quinn' },
    { from: 'agent:quinn', to: 'agent:remy' },
    { from: 'agent:sage', to: 'agent:quinn' },
    { from: 'agent:quinn', to: 'agent:sage' },
  ]);
  expect(authorizedDirectedRoutes('supervisor', 'agent:quinn', ['agent:remy', 'agent:sage']).visible).toEqual([]);
  expect(authorizedDirectedRoutes('supervisor', '', ['agent:remy', 'agent:sage']).visible).toEqual([]);
});

it('treats empty and singleton membership as empty policy without inventing Agents', () => {
  expect(authorizedDirectedRoutes('mesh', '', []).visible).toEqual([]);
  expect(authorizedDirectedRoutes('mesh', '', ['agent:solo']).visible).toEqual([]);
  expect(authorizedDirectedRoutes('supervisor', 'agent:solo', ['agent:solo']).visible).toEqual([]);
});

it('renders authorized mesh topology and never labels it as observed paths', () => {
  render(<DirectRouteTopology mode="mesh" supervisorAgentId="" memberIds={['agent:quinn', 'agent:remy']} />);
  const region = screen.getByRole('region', { name: 'Authorized routes' });
  expect(within(region).getByText('Authorized routes')).toBeVisible();
  expect(within(region).getByText(/Sessions must also share a collaboration/)).toBeVisible();
  expect(screen.queryByText('Observed paths')).toBeNull();
  expect(within(region).getByLabelText('agent:quinn to agent:remy, authorized')).toBeVisible();
  expect(within(region).getByLabelText('agent:remy to agent:quinn, authorized')).toBeVisible();
  expect(within(region).getAllByText('Authorized')).toHaveLength(2);
});

it('explains a removed supervisor without inventing sample identities', () => {
  render(
    <DirectRouteTopology mode="supervisor" supervisorAgentId="agent:quinn" memberIds={['agent:remy', 'agent:sage']} />,
  );
  expect(screen.getByRole('status')).toHaveTextContent(/outside current membership/);
  expect(screen.queryByText(/agent:example/)).toBeNull();
  expect(screen.queryByText(/sample/i)).toBeNull();
  expect(screen.queryByRole('list')).toBeNull();
});

it('bounds dense mesh rows and explains overflow deterministically', () => {
  const members = Array.from({ length: 4096 }, (_, index) => `agent:m${index}`);
  const total = authorizedDirectedRoutes('mesh', '', members).total;
  expect(total).toBe(4096 * 4095);

  render(<DirectRouteTopology mode="mesh" supervisorAgentId="" memberIds={members} />);
  const items = within(screen.getByRole('list')).getAllByRole('listitem');
  expect(items).toHaveLength(MAX_VISIBLE_AUTHORIZED_ROUTES);
  expect(items[0]).toHaveAccessibleName(/agent:m0 to agent:m1, authorized/);
  expect(screen.getByRole('note')).toHaveTextContent(
    `Showing ${MAX_VISIBLE_AUTHORIZED_ROUTES} of ${total} permitted routes.`,
  );
});
