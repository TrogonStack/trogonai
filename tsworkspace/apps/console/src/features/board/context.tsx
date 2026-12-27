import { createContext, useContext, type ReactNode } from 'react';

import type { BoardClient } from './client';

const Context = createContext<BoardClient | undefined>(undefined);
const SessionTag = createContext<string | undefined>(undefined);

export function BoardClientProvider({
  client,
  sessionTag,
  children,
}: {
  client: BoardClient;
  sessionTag?: string;
  children: ReactNode;
}) {
  return (
    <Context value={client}>
      <SessionTag value={sessionTag}>{children}</SessionTag>
    </Context>
  );
}

// The session this tab shows, for the terminal socket. Board calls already carry it through the client.
export function useBoardSessionTag(): string | undefined {
  return useContext(SessionTag);
}

export function useBoardClient(): BoardClient {
  const client = useContext(Context);
  if (!client) throw new Error('BoardClientProvider is missing.');
  return client;
}
