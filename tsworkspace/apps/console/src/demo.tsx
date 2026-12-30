import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { RouterProvider } from '@tanstack/react-router';
import { useEffect, useState } from 'react';

import { DashboardCapabilities, useDashboardCapabilities } from './components/dashboard-capabilities';
import { createFakeBackend } from './fake-backend';
import { CardCaptureProvider } from './features/agent-vault/capture/context';
import { selectCardCaptureMode } from './features/agent-vault/capture/select';
import { AgentVaultClientProvider } from './features/agent-vault/context';
import { selectAgentVaultClients } from './features/agent-vault/http';
import { TenantCustodyClientProvider } from './features/custody/context';
import { EnvironmentsClientProvider } from './features/environments/context';
import { SourcesClientProvider } from './features/gateway-sources/context';
import { HierarchyClientProvider } from './features/hierarchy/context';
import { NatsAdministrationClientProvider } from './features/nats-administration/context';
import { ProjectsClientProvider } from './features/projects/context';
import { ProviderConnectionsClientProvider } from './features/provider-connections/context';
import { SchedulesClientProvider } from './features/schedules/context';
import { selectSchedulesClients } from './features/schedules/http';
import { SecretsClientProvider } from './features/secrets/context';
import { getRouter } from './router';

export default function Demo() {
  const capabilities = useDashboardCapabilities();
  const [{ queryClient, backend, router, agentVaultClients, schedulesClients, cardCaptureMode }] = useState(() => {
    const queryClient = new QueryClient();
    const backend = createFakeBackend({ latencyMs: 250 });
    return {
      queryClient,
      backend,
      router: getRouter(queryClient),
      agentVaultClients: selectAgentVaultClients(import.meta.env.VITE_TROGONAI_AGENT_VAULT, backend.agentVault),
      schedulesClients: selectSchedulesClients(import.meta.env.VITE_TROGONAI_SCHEDULER, backend.schedules),
      cardCaptureMode: selectCardCaptureMode(
        import.meta.env.VITE_TROGONAI_AGENT_VAULT,
        import.meta.env.VITE_TROGONAI_AGENT_VAULT_CARD_PUBLISHABLE_KEY,
      ),
    };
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
      <DashboardCapabilities value={new Set(['provider-settings', ...capabilities])}>
        <ProviderConnectionsClientProvider client={backend.providerConnections}>
          <HierarchyClientProvider client={backend.hierarchy}>
            <ProjectsClientProvider client={backend.projects}>
              <EnvironmentsClientProvider clients={backend.environments}>
                <SecretsClientProvider clients={backend.secrets}>
                  <AgentVaultClientProvider clients={agentVaultClients}>
                    <CardCaptureProvider mode={cardCaptureMode}>
                      <SourcesClientProvider clients={backend.gatewaySources}>
                        <SchedulesClientProvider clients={schedulesClients}>
                          <TenantCustodyClientProvider client={backend.keyCustody}>
                            <NatsAdministrationClientProvider client={backend.natsAdministration}>
                              <RouterProvider router={router} />
                            </NatsAdministrationClientProvider>
                          </TenantCustodyClientProvider>
                        </SchedulesClientProvider>
                      </SourcesClientProvider>
                    </CardCaptureProvider>
                  </AgentVaultClientProvider>
                </SecretsClientProvider>
              </EnvironmentsClientProvider>
            </ProjectsClientProvider>
          </HierarchyClientProvider>
        </ProviderConnectionsClientProvider>
      </DashboardCapabilities>
    </QueryClientProvider>
  );
}
