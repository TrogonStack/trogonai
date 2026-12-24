import { FaultAlert } from '@/components/fault-alert';
import { PageHeader } from '@/components/page-header';
import { AddProviderMenu } from '@/features/provider-connections/components/add-provider-menu';
import { ConnectionStats, ConnectionStatsSkeleton } from '@/features/provider-connections/components/connection-stats';
import {
  ConnectionsTable,
  ConnectionsTableSkeleton,
} from '@/features/provider-connections/components/connections-table';
import { useConnectionsQuery } from '@/features/provider-connections/queries';

export function ProvidersScreen() {
  const query = useConnectionsQuery();

  return (
    <div className="flex flex-col gap-6">
      <PageHeader
        eyebrow="Model access"
        title="Provider connections"
        description="Connect model providers, review their models and manage how requests are routed."
        actions={<AddProviderMenu />}
      />
      {query.isError ? <FaultAlert error={query.error} title="Could not load connections" /> : null}
      {query.isPending ? (
        <>
          <ConnectionStatsSkeleton />
          <ConnectionsTableSkeleton />
        </>
      ) : query.data ? (
        <>
          {query.data.length > 0 ? <ConnectionStats connections={query.data} /> : null}
          <ConnectionsTable connections={query.data} />
        </>
      ) : null}
    </div>
  );
}
