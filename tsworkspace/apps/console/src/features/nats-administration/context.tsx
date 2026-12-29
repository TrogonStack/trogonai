import { createContext, useContext, type ReactNode } from 'react';

import type { NatsAdministrationClient } from './client';

const NatsAdministrationClientContext = createContext<NatsAdministrationClient | undefined>(undefined);

export function NatsAdministrationClientProvider({
  client,
  children,
}: {
  client: NatsAdministrationClient;
  children: ReactNode;
}) {
  return <NatsAdministrationClientContext value={client}>{children}</NatsAdministrationClientContext>;
}

export function useNatsAdministrationClient(): NatsAdministrationClient {
  const client = useContext(NatsAdministrationClientContext);
  if (!client) throw new Error('NatsAdministrationClientProvider is missing from the component tree.');
  return client;
}
