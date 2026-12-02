import { Link } from '@tanstack/react-router';
import {
  createColumnHelper,
  flexRender,
  getCoreRowModel,
  getSortedRowModel,
  useReactTable,
  type ExpandedState,
  type SortingState,
} from '@tanstack/react-table';
import { ProviderAccessScope, ProviderConnectionLifecycle, ProviderProtocol } from '@trogonai/proto';
import {
  ActivityIcon,
  ArrowDownIcon,
  ArrowUpIcon,
  ChevronRightIcon,
  PlugIcon,
  SearchXIcon,
  ServerIcon,
  ShieldIcon,
  WaypointsIcon,
  XIcon,
} from 'lucide-react';
import { Fragment, useId, useMemo, useState } from 'react';

import { TableFooter, TableSkeleton } from '@/components/data-table';
import {
  FilterBar,
  applyFilters,
  emptyFilterState,
  facetFromRows,
  type FilterFacet,
  type FilterState,
  type TextMatcher,
} from '@/components/filter-bar';
import {
  ConnectionLifecycleBadge,
  EligibilityIndicator,
  StatusDot,
  connectionTone,
} from '@/components/lifecycle-badge';
import { ProviderAvatar } from '@/components/provider-avatar';
import { ScrambleText } from '@/components/scramble-text';
import { Button, buttonVariants } from '@/components/ui/button';
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from '@/components/ui/table';
import { cn } from '@/lib/utils';

import { accessScopeLabels, connectionLifecycleLabels, protocolLabels } from '../domain/labels';
import { describeEndpoint, endpointHost, type ConnectionView, type EndpointView } from '../domain/view';
import { AddProviderMenu } from './add-provider-menu';
import { ConnectionOverview } from './connection-overview';

const columnHelper = createColumnHelper<ConnectionView>();

const matchesText: TextMatcher<ConnectionView> = (connection, needle) =>
  [
    connection.id,
    connection.displayName,
    connection.providerId,
    describeEndpoint(connection.endpoint),
    ...connection.models.map((model) => model.identifier),
  ]
    .join(' ')
    .toLowerCase()
    .includes(needle);

function EndpointCell({ endpoint }: { endpoint: EndpointView }) {
  if (endpoint.kind === 'deployment-local') {
    return (
      <span
        title={describeEndpoint(endpoint)}
        className="text-muted-foreground inline-flex items-center gap-1.5 font-mono text-xs"
      >
        <ServerIcon className="size-3.5 shrink-0" aria-hidden="true" />
        local · {endpoint.endpointId}
      </span>
    );
  }
  return (
    <span title={endpoint.baseUrl} className="block max-w-40 truncate font-mono text-xs">
      {endpointHost(endpoint.baseUrl)}
    </span>
  );
}

function PreferenceChip({ value }: { value: number }) {
  return (
    <span
      title="Routing preference"
      className="border-border bg-surface-deep/60 text-muted-foreground inline-flex h-5 items-center rounded-sm border px-1.5 font-mono text-[11px] tabular-nums"
    >
      {value > 0 ? `+${value}` : value}
    </span>
  );
}

function panelId(overviewId: string, rowId: string): string {
  return `${overviewId}-${rowId}`;
}

function buildColumns(overviewId: string) {
  return [
    columnHelper.display({
      id: 'expand',
      header: () => <span className="sr-only">Details</span>,
      cell: ({ row }) => (
        <Button
          type="button"
          variant="ghost"
          size="icon-sm"
          aria-label={`Details for ${row.original.displayName || row.original.id}`}
          aria-expanded={row.getIsExpanded()}
          aria-controls={row.getIsExpanded() ? panelId(overviewId, row.id) : undefined}
          onClick={row.getToggleExpandedHandler()}
        >
          <ChevronRightIcon className={cn('size-4 transition-transform', row.getIsExpanded() && 'rotate-90')} />
        </Button>
      ),
    }),
    columnHelper.accessor((row) => row.displayName || row.id, {
      id: 'name',
      header: 'Connection',
      cell: ({ row }) => (
        <div className="flex min-w-0 items-center gap-2.5">
          <ProviderAvatar
            providerId={row.original.providerId}
            name={row.original.displayName}
            muted={row.original.lifecycle === ProviderConnectionLifecycle.REVOKED}
          />
          <div className="flex min-w-0 flex-col">
            <Link
              to="/providers/$connectionId"
              params={{ connectionId: row.original.id }}
              className="truncate text-[13px] leading-5 font-medium outline-none hover:underline focus-visible:underline"
            >
              {row.original.displayName || row.original.id}
            </Link>
            <ScrambleText text={row.original.id} className="text-muted-foreground truncate text-[11px] leading-4" />
          </div>
        </div>
      ),
    }),
    columnHelper.accessor((row) => describeEndpoint(row.endpoint), {
      id: 'endpoint',
      header: 'Endpoint',
      cell: ({ row }) => <EndpointCell endpoint={row.original.endpoint} />,
    }),
    columnHelper.accessor('lifecycle', {
      header: 'Status',
      cell: ({ getValue }) => <ConnectionLifecycleBadge lifecycle={getValue()} />,
    }),
    columnHelper.accessor('preference', {
      id: 'routing',
      header: 'Routing',
      cell: ({ row }) => (
        <div className="flex items-center gap-2">
          <EligibilityIndicator eligibility={row.original.eligibility} />
          <PreferenceChip value={row.original.preference} />
        </div>
      ),
    }),
    columnHelper.accessor((row) => row.models.length, {
      id: 'models',
      header: 'Models',
      cell: ({ row }) => (
        <Button
          type="button"
          variant="link"
          size="sm"
          onClick={() => row.toggleExpanded()}
          aria-expanded={row.getIsExpanded()}
          aria-controls={row.getIsExpanded() ? panelId(overviewId, row.id) : undefined}
          aria-label={`Show models for ${row.original.displayName || row.original.id}`}
        >
          {row.original.models.length} allowed {row.original.models.length === 1 ? 'model' : 'models'}
        </Button>
      ),
    }),
    columnHelper.display({
      id: 'open',
      header: () => <span className="sr-only">Manage</span>,
      cell: ({ row }) => (
        <Link
          to="/providers/$connectionId"
          params={{ connectionId: row.original.id }}
          className={buttonVariants({ variant: 'ghost', size: 'sm' })}
          aria-label={`Manage ${row.original.displayName || row.original.id}`}
        >
          Manage
        </Link>
      ),
    }),
  ];
}

export function ConnectionsTableSkeleton() {
  return <TableSkeleton label="Loading connections" leading />;
}

function buildFacets(connections: readonly ConnectionView[]): FilterFacet<ConnectionView>[] {
  const provider = facetFromRows({
    key: 'provider',
    label: 'Provider',
    icon: <PlugIcon aria-hidden="true" />,
    rows: connections,
    accessor: (row) => row.providerId,
    describe: (value) => ({
      label: value,
      icon: <ProviderAvatar providerId={value} size="sm" className="size-4 rounded-[3px] text-[9px]" />,
    }),
  });
  const status = facetFromRows({
    key: 'status',
    label: 'Status',
    icon: <ActivityIcon aria-hidden="true" />,
    rows: connections,
    accessor: (row) => String(row.lifecycle),
    describe: (value) => {
      const lifecycle = Number(value) as ProviderConnectionLifecycle;
      return { label: connectionLifecycleLabels[lifecycle], icon: <StatusDot tone={connectionTone(lifecycle)} /> };
    },
  });
  const scope = facetFromRows({
    key: 'scope',
    label: 'Access scope',
    icon: <ShieldIcon aria-hidden="true" />,
    rows: connections,
    accessor: (row) => String(row.accessScope),
    describe: (value) => ({ label: accessScopeLabels[Number(value) as ProviderAccessScope] }),
  });
  const endpoint = facetFromRows({
    key: 'endpoint',
    label: 'Endpoint',
    icon: <ServerIcon aria-hidden="true" />,
    rows: connections,
    accessor: (row) => row.endpoint.kind,
    describe: (value) => ({ label: value === 'network' ? 'Network' : 'Deployment local' }),
  });
  const protocol = facetFromRows({
    key: 'protocol',
    label: 'Protocol',
    icon: <WaypointsIcon aria-hidden="true" />,
    rows: connections,
    accessor: (row) => row.protocols.map(String),
    describe: (value) => ({ label: protocolLabels[Number(value) as ProviderProtocol] }),
  });
  return [provider, status, scope, endpoint, protocol].filter((facet) => facet.values.length > 0);
}

export function ConnectionsTable({ connections }: { connections: readonly ConnectionView[] }) {
  const overviewId = useId();
  const columns = useMemo(() => buildColumns(overviewId), [overviewId]);
  const [sorting, setSorting] = useState<SortingState>([]);
  const [expanded, setExpanded] = useState<ExpandedState>({});
  const [filters, setFilters] = useState<FilterState>(emptyFilterState);
  const facets = useMemo(() => buildFacets(connections), [connections]);
  const visible = useMemo(
    () => applyFilters(connections, filters, facets, matchesText),
    [connections, filters, facets],
  );
  const clear = () => setFilters(emptyFilterState);
  const table = useReactTable({
    data: visible as ConnectionView[],
    columns,
    state: { sorting, expanded },
    onSortingChange: setSorting,
    onExpandedChange: setExpanded,
    getRowId: (row) => row.id,
    getRowCanExpand: () => true,
    getCoreRowModel: getCoreRowModel(),
    getSortedRowModel: getSortedRowModel(),
  });

  if (connections.length === 0) {
    return (
      <section
        aria-label="Connect your first provider"
        className="border-border bg-card flex flex-col items-center gap-6 rounded-lg border px-6 py-14 text-center"
      >
        <div aria-hidden="true" className="flex items-center gap-3">
          <ProviderAvatar providerId="openai" name="OpenAI" size="lg" />
          <ProviderAvatar providerId="anthropic" name="Anthropic" size="lg" />
          <ProviderAvatar providerId="google-gemini" name="Gemini" size="lg" />
        </div>
        <div className="flex max-w-md flex-col gap-2">
          <h2 className="text-lg font-medium">Connect your first provider</h2>
          <p className="text-muted-foreground text-sm">
            Bring your model provider accounts into one place. Choose a provider, configure its models and credentials,
            then activate the connection.
          </p>
        </div>
        <AddProviderMenu align="start" />
        <p className="text-muted-foreground max-w-sm text-xs">
          Use a preset to get started, or connect a custom endpoint. You can add multiple connections for the same
          provider.
        </p>
      </section>
    );
  }

  return (
    <div className="border-border bg-card min-w-0 overflow-hidden rounded-lg border shadow-[inset_0_1px_0_0_var(--highlight)]">
      <div className="border-border border-b p-3">
        <FilterBar
          label="Filter connections"
          placeholder="Filter by name, provider, endpoint or model"
          rows={connections}
          facets={facets}
          state={filters}
          onChange={setFilters}
          matchesText={matchesText}
        />
      </div>
      {visible.length === 0 ? (
        <div role="status" className="flex flex-col items-center gap-4 px-6 py-14 text-center">
          <SearchXIcon aria-hidden="true" className="text-muted-foreground size-8" />
          <div className="flex max-w-sm flex-col gap-2">
            <h2 className="text-sm font-medium">No matching providers</h2>
            <p className="text-muted-foreground text-[13px]">
              Try another provider name, endpoint or model, or clear your filters to see all connections.
            </p>
          </div>
          <Button type="button" variant="outline" size="sm" onClick={clear}>
            <XIcon data-icon="inline-start" />
            Clear filters
          </Button>
        </div>
      ) : (
        <Table aria-label="Provider connections" className="min-w-[760px]">
          <TableHeader>
            {table.getHeaderGroups().map((group) => (
              <TableRow key={group.id} className="hover:bg-transparent">
                {group.headers.map((header) => {
                  const sorted = header.column.getIsSorted();
                  return (
                    <TableHead
                      key={header.id}
                      aria-sort={sorted === 'asc' ? 'ascending' : sorted === 'desc' ? 'descending' : 'none'}
                    >
                      {header.column.getCanSort() ? (
                        <button
                          type="button"
                          onClick={header.column.getToggleSortingHandler()}
                          className="focus-visible:ring-ring/60 flex items-center gap-1 rounded-sm outline-none focus-visible:ring-2"
                        >
                          {flexRender(header.column.columnDef.header, header.getContext())}
                          {sorted === 'asc' ? <ArrowUpIcon className="size-3" aria-hidden="true" /> : null}
                          {sorted === 'desc' ? <ArrowDownIcon className="size-3" aria-hidden="true" /> : null}
                        </button>
                      ) : (
                        flexRender(header.column.columnDef.header, header.getContext())
                      )}
                    </TableHead>
                  );
                })}
              </TableRow>
            ))}
          </TableHeader>
          <TableBody>
            {table.getRowModel().rows.map((row) => (
              <Fragment key={row.id}>
                <TableRow
                  className={cn(
                    'cursor-pointer',
                    row.original.lifecycle === ProviderConnectionLifecycle.REVOKED && 'text-muted-foreground',
                  )}
                  onClick={(event) => {
                    if ((event.target as HTMLElement).closest('a,button')) return;
                    row.toggleExpanded();
                  }}
                >
                  {row.getVisibleCells().map((cell) => (
                    <TableCell key={cell.id}>{flexRender(cell.column.columnDef.cell, cell.getContext())}</TableCell>
                  ))}
                </TableRow>
                {row.getIsExpanded() ? (
                  <TableRow className="hover:bg-transparent">
                    <TableCell colSpan={columns.length} className="p-0">
                      <div
                        id={panelId(overviewId, row.id)}
                        role="region"
                        aria-label={`Details for ${row.original.displayName || row.original.id}`}
                      >
                        <ConnectionOverview connection={row.original} />
                      </div>
                    </TableCell>
                  </TableRow>
                ) : null}
              </Fragment>
            ))}
          </TableBody>
        </Table>
      )}
      <TableFooter shown={visible.length} total={connections.length} noun="connection" />
    </div>
  );
}
