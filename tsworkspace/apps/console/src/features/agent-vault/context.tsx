import { createContext, useContext, type ReactNode } from 'react';

import { unresolvedClient, useCurrentProjectId } from '@/features/projects/current-project';

import type { AgentVaultClient, AgentVaultClients } from './client';

const AgentVaultClientsContext = createContext<AgentVaultClients | undefined>(undefined);

const unresolved = unresolvedClient<AgentVaultClient>();

export function AgentVaultClientProvider({ clients, children }: { clients: AgentVaultClients; children: ReactNode }) {
  return <AgentVaultClientsContext value={clients}>{children}</AgentVaultClientsContext>;
}

export function useAgentVaultClient(): AgentVaultClient {
  const clients = useContext(AgentVaultClientsContext);
  const projectId = useCurrentProjectId();
  if (!clients) throw new Error('AgentVaultClientProvider is missing from the component tree.');
  return projectId ? clients.forProject(projectId) : unresolved;
}
