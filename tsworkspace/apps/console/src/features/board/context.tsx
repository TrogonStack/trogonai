import { createContext, useContext, type ReactNode } from 'react';

import type { BoardClient } from './client';

const Context = createContext<BoardClient | undefined>(undefined);

export function BoardClientProvider({ client, children }: { client: BoardClient; children: ReactNode }) {
  return <Context value={client}>{children}</Context>;
}

export function useBoardClient(): BoardClient {
  const client = useContext(Context);
  if (!client) throw new Error('BoardClientProvider is missing.');
  return client;
}
