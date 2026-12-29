import { useQuery } from '@tanstack/react-query';

import { useNatsAdministrationClient } from './context';

const root = ['nats-administration'] as const;

export const natsAdministrationKeys = {
  all: root,
  inventory: [...root, 'inventory'] as const,
};

export function useNatsAdministrationInventoryQuery(environmentId: string) {
  const client = useNatsAdministrationClient();
  return useQuery({
    queryKey: [...natsAdministrationKeys.inventory, environmentId],
    queryFn: ({ signal }) => client.loadInventory(environmentId, signal),
    staleTime: 10_000,
  });
}
