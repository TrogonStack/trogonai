import { createContext, useContext, type ReactNode } from 'react';

import { unresolvedClient, useCurrentProjectId } from '@/features/projects/current-project';

import type { SchedulerService, SchedulesClient, SchedulesClients } from './client';
const Context = createContext<SchedulesClients | undefined>(undefined);
const unresolved = unresolvedClient<SchedulesClient>();
export function SchedulesClientProvider({ clients, children }: { clients: SchedulesClients; children: ReactNode }) {
  return <Context value={clients}>{children}</Context>;
}
/** The live scheduler, or nothing while the screens run on the in-memory demo. */
export function useSchedulerService(): SchedulerService | undefined {
  return useContext(Context)?.service;
}
export function useSchedulesClient(): SchedulesClient {
  const clients = useContext(Context);
  const project = useCurrentProjectId();
  if (!clients) throw new Error('SchedulesClientProvider is missing.');
  return project ? clients.forProject(project) : unresolved;
}
