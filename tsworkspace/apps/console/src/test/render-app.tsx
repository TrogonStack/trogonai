import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { RouterProvider, createMemoryHistory } from '@tanstack/react-router';
import { render } from '@testing-library/react';

import { DashboardCapabilities } from '@/components/dashboard-capabilities';
import { createFakeBackend, type FakeBackend } from '@/fake-backend';
import { AgentVaultClientProvider } from '@/features/agent-vault/context';
import { TenantCustodyClientProvider } from '@/features/custody/context';
import { EnvironmentsClientProvider } from '@/features/environments/context';
import { SourcesClientProvider } from '@/features/gateway-sources/context';
import { HierarchyClientProvider } from '@/features/hierarchy/context';
import { NatsAdministrationClientProvider } from '@/features/nats-administration/context';
import { ProjectsClientProvider } from '@/features/projects/context';
import { ProviderConnectionsClientProvider } from '@/features/provider-connections/context';
import type { SchedulesClients } from '@/features/schedules/client';
import { SchedulesClientProvider } from '@/features/schedules/context';
import { SecretsClientProvider } from '@/features/secrets/context';
import type { DashboardFeature } from '@/lib/dashboard-features';

import { getRouter } from '../router';

export function renderApp(
  path: string,
  backend: FakeBackend | undefined = createFakeBackend({ latencyMs: 0 }),
  featuresOrSchedules: readonly DashboardFeature[] | SchedulesClients = [],
  schedulesOverride?: SchedulesClients,
) {
  const resolvedBackend = backend ?? createFakeBackend({ latencyMs: 0 });
  const features = Array.isArray(featuresOrSchedules) ? featuresOrSchedules : [];
  const schedules: SchedulesClients =
    schedulesOverride ??
    (Array.isArray(featuresOrSchedules) ? resolvedBackend.schedules : (featuresOrSchedules as SchedulesClients));
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false, gcTime: 0 } } });
  const router = getRouter(queryClient, createMemoryHistory({ initialEntries: [path] }));
  const view = render(
    <QueryClientProvider client={queryClient}>
      <DashboardCapabilities value={new Set<DashboardFeature>(['provider-settings', ...features])}>
        <ProviderConnectionsClientProvider client={resolvedBackend.providerConnections}>
          <HierarchyClientProvider client={resolvedBackend.hierarchy}>
            <ProjectsClientProvider client={resolvedBackend.projects}>
              <EnvironmentsClientProvider clients={resolvedBackend.environments}>
                <SecretsClientProvider clients={resolvedBackend.secrets}>
                  <AgentVaultClientProvider clients={resolvedBackend.agentVault}>
                    <SourcesClientProvider clients={resolvedBackend.gatewaySources}>
                      <SchedulesClientProvider clients={schedules}>
                        <TenantCustodyClientProvider client={resolvedBackend.keyCustody}>
                          <NatsAdministrationClientProvider client={resolvedBackend.natsAdministration}>
                            <RouterProvider router={router} />
                          </NatsAdministrationClientProvider>
                        </TenantCustodyClientProvider>
                      </SchedulesClientProvider>
                    </SourcesClientProvider>
                  </AgentVaultClientProvider>
                </SecretsClientProvider>
              </EnvironmentsClientProvider>
            </ProjectsClientProvider>
          </HierarchyClientProvider>
        </ProviderConnectionsClientProvider>
      </DashboardCapabilities>
    </QueryClientProvider>,
  );
  return {
    ...view,
    client: resolvedBackend.providerConnections,
    projects: resolvedBackend.projects,
    hierarchy: resolvedBackend.hierarchy,
    secrets: resolvedBackend.secrets,
    agentVault: resolvedBackend.agentVault,
    environments: resolvedBackend.environments,
    sources: resolvedBackend.gatewaySources,
    custody: resolvedBackend.keyCustody,
    natsAdministration: resolvedBackend.natsAdministration,
    queryClient,
    router,
  };
}
