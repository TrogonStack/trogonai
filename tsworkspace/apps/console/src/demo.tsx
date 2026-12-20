import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { RouterProvider } from '@tanstack/react-router';
import { useEffect, useState } from 'react';

import { createFakeBackend } from './fake-backend';
import { AgentVaultClientProvider } from './features/agent-vault/context';
import { TenantCustodyClientProvider } from './features/custody/context';
import { EnvironmentsClientProvider } from './features/environments/context';
import { SourcesClientProvider } from './features/gateway-sources/context';
import { HierarchyClientProvider } from './features/hierarchy/context';
import { ProjectsClientProvider } from './features/projects/context';
import { ProviderConnectionsClientProvider } from './features/provider-connections/context';
import { SchedulesClientProvider } from './features/schedules/context';
import { SecretsClientProvider } from './features/secrets/context';
import { getRouter } from './router';

export default function Demo() {
  const [{ queryClient, backend, router }] = useState(() => {
    const queryClient = new QueryClient();
    return { queryClient, backend: createFakeBackend({ latencyMs: 250 }), router: getRouter(queryClient) };
  });

  useEffect(() => {
    return () => {
      router.cancelMatches();
      router.clearCache();
      router.history.destroy();
      queryClient.clear();
    };
  }, [queryClient, router]);

  return (
    <QueryClientProvider client={queryClient}>
      <ProviderConnectionsClientProvider client={backend.providerConnections}>
        <HierarchyClientProvider client={backend.hierarchy}>
          <ProjectsClientProvider client={backend.projects}>
            <EnvironmentsClientProvider clients={backend.environments}>
              <SecretsClientProvider clients={backend.secrets}>
                <AgentVaultClientProvider clients={backend.agentVault}>
                  <SourcesClientProvider clients={backend.gatewaySources}>
                    <SchedulesClientProvider clients={backend.schedules}>
                      <TenantCustodyClientProvider client={backend.keyCustody}>
                        <RouterProvider router={router} />
                      </TenantCustodyClientProvider>
                    </SchedulesClientProvider>
                  </SourcesClientProvider>
                </AgentVaultClientProvider>
              </SecretsClientProvider>
            </EnvironmentsClientProvider>
          </ProjectsClientProvider>
        </HierarchyClientProvider>
      </ProviderConnectionsClientProvider>
    </QueryClientProvider>
  );
}
