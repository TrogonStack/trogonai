import { DatabaseIcon, GitBranchIcon, RadioIcon, ShieldCheckIcon, TriangleAlertIcon, UsersIcon } from 'lucide-react';
import { useState } from 'react';

import { useDashboardCapabilities } from '@/components/dashboard-capabilities';
import { TableEmptyState, TableFooter, TableSkeleton } from '@/components/data-table';
import { FaultAlert } from '@/components/fault-alert';
import { StatusPill } from '@/components/lifecycle-badge';
import { PageHeader } from '@/components/page-header';
import { Stat, StatStrip, StatStripSkeleton } from '@/components/stat-strip';
import { Badge } from '@/components/ui/badge';
import { Input } from '@/components/ui/input';
import { Segmented } from '@/components/ui/segmented';
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from '@/components/ui/table';
import type {
  NatsAdministrationResource,
  NatsAdministrationInventorySectionKind,
} from '@/features/nats-administration/domain/inventory';
import { useNatsAdministrationInventoryQuery } from '@/features/nats-administration/queries';
import {
  natsInventorySection,
  natsResourceDetails,
  natsResourceEvidence,
  natsResourceKindLabels,
  natsResourceScope,
  natsResourceStateView,
  summarizeNatsInventory,
  type NatsInventorySection,
} from '@/features/nats-administration/view';

const sectionLabels: Record<NatsInventorySection, string> = {
  all: 'All',
  environment: 'Environment',
  identity: 'Identity',
  jetstream: 'JetStream',
  storage: 'Storage',
  leaf: 'Leaf',
};

const inventorySectionKindLabels: Record<NatsAdministrationInventorySectionKind, string> = {
  operators: 'Operators',
  accounts: 'Accounts',
  streams: 'Streams',
  consumers: 'Consumers',
  key_value_buckets: 'KV buckets',
  object_stores: 'Object Stores',
  leaf_nodes: 'Leaf nodes',
};

function RedactedFields({ fields }: { fields?: readonly string[] }) {
  if (!fields || fields.length === 0) return null;
  return (
    <span className="flex flex-wrap gap-1">
      {fields.map((field) => (
        <Badge key={field} variant="outline">
          {field.replaceAll('_', ' ')}
        </Badge>
      ))}
    </span>
  );
}

function ResourceRow({ resource }: { resource: NatsAdministrationResource }) {
  const state = natsResourceStateView(resource.state);
  return (
    <TableRow>
      <TableCell>
        <div className="flex min-w-0 flex-col">
          <span className="truncate text-[13px] leading-5 font-medium">{resource.displayName}</span>
          <span className="text-muted-foreground truncate font-mono text-[11px] leading-4">{resource.id}</span>
        </div>
      </TableCell>
      <TableCell>{natsResourceKindLabels[resource.kind]}</TableCell>
      <TableCell>
        <div className="flex min-w-0 flex-col">
          <span className="truncate text-[13px] leading-5">{natsResourceScope(resource)}</span>
          <span className="text-muted-foreground truncate text-[11px] leading-4">{natsResourceDetails(resource)}</span>
        </div>
      </TableCell>
      <TableCell>
        <div className="flex flex-wrap items-center gap-1.5">
          <StatusPill tone={state.tone} label={state.label} />
          {resource.state.kind === 'redacted' ? <RedactedFields fields={resource.state.fields} /> : null}
        </div>
      </TableCell>
      <TableCell className="text-muted-foreground font-mono text-[11px]">
        {natsResourceEvidence(resource.state)}
      </TableCell>
    </TableRow>
  );
}

export function NatsAdministrationScreen({ environmentId }: { environmentId: string }) {
  const features = useDashboardCapabilities();
  if (!features.has('nats-administration')) {
    return (
      <section role="alert" className="border-info/35 bg-info-soft text-info-ink rounded-lg border p-4 text-sm">
        NATS Administration is not enabled for this Console.
      </section>
    );
  }
  return <NatsAdministrationInventoryScreen environmentId={environmentId} />;
}

function NatsAdministrationInventoryScreen({ environmentId }: { environmentId: string }) {
  const query = useNatsAdministrationInventoryQuery(environmentId);
  const [section, setSection] = useState<NatsInventorySection>('all');
  const [search, setSearch] = useState('');
  const inventory = query.data;
  const resources = inventory?.resources ?? [];
  const summary = inventory ? summarizeNatsInventory(inventory) : undefined;
  const attentionSections =
    inventory?.sections.filter((section) => section.state === 'unavailable' || section.state === 'stale') ?? [];
  const visible = resources.filter((resource) => {
    if (section !== 'all' && natsInventorySection(resource) !== section) return false;
    const needle = search.trim().toLowerCase();
    if (needle === '') return true;
    const state = natsResourceStateView(resource.state);
    return [
      resource.displayName,
      resource.id,
      natsResourceKindLabels[resource.kind],
      natsResourceScope(resource),
      natsResourceDetails(resource),
      state.label,
      resource.state.kind,
    ]
      .join(' ')
      .toLowerCase()
      .includes(needle);
  });

  return (
    <div className="flex flex-col gap-6">
      <PageHeader
        eyebrow="Infrastructure"
        title="NATS Administration"
        badge={<Badge variant="outline">Read only</Badge>}
        description="Environment health and inventory read by the Console server. The browser never connects to NATS or receives seed material."
      />
      {query.error ? <FaultAlert error={query.error} title="NATS Administration is unavailable" /> : null}
      {!inventory ? (
        query.error ? null : (
          <div className="flex flex-col gap-6" role="status" aria-busy="true">
            <span className="sr-only">Loading NATS inventory</span>
            <StatStripSkeleton />
            <TableSkeleton label="Loading NATS inventory" />
          </div>
        )
      ) : (
        <>
          <section
            aria-label="Environment health"
            className="border-border bg-card grid gap-3 rounded-lg border p-4 sm:grid-cols-2 lg:grid-cols-4"
          >
            <div className="flex min-w-0 flex-col gap-1">
              <span className="micro text-muted-foreground text-[10px]">Environment</span>
              <span className="truncate font-mono text-[13px]">{inventory.health.environmentId}</span>
            </div>
            <div className="flex min-w-0 flex-col gap-1">
              <span className="micro text-muted-foreground text-[10px]">Server</span>
              <span className="truncate text-[13px]">{inventory.health.serverName}</span>
              <span className="text-muted-foreground truncate font-mono text-[11px]">
                {inventory.health.serverId} · {inventory.health.version}
              </span>
            </div>
            <div className="flex min-w-0 flex-col gap-1">
              <span className="micro text-muted-foreground text-[10px]">Cluster</span>
              <span className="truncate text-[13px]">{inventory.health.cluster || 'Not reported'}</span>
              <span className="text-muted-foreground truncate text-[11px]">
                {inventory.health.domain || 'No domain'} · JetStream {inventory.health.jetstreamEnabled ? 'on' : 'off'}
              </span>
            </div>
            <div className="flex min-w-0 flex-col gap-1">
              <span className="micro text-muted-foreground text-[10px]">Health</span>
              <StatusPill
                tone={
                  inventory.health.state === 'healthy'
                    ? 'success'
                    : inventory.health.state === 'degraded'
                      ? 'warning'
                      : 'danger'
                }
                label={inventory.health.state}
              />
            </div>
          </section>
          <StatStrip label="NATS inventory summary">
            <Stat
              label="Identity"
              value={summary?.identity ?? 0}
              caption="Operators, accounts, users and credentials"
              icon={UsersIcon}
              led="[--led:var(--primary)]"
            />
            <Stat
              label="JetStream"
              value={summary?.jetstream ?? 0}
              caption="Streams and consumers"
              icon={DatabaseIcon}
              led="[--led:var(--success)]"
            />
            <Stat
              label="Storage"
              value={summary?.storage ?? 0}
              caption="KV and Object Store buckets"
              icon={ShieldCheckIcon}
              led="[--led:var(--info)]"
            />
            <Stat
              label="Leaf nodes"
              value={summary?.leaf ?? 0}
              caption="Observed leaf topology"
              icon={GitBranchIcon}
              led="[--led:var(--primary)]"
            />
          </StatStrip>
          {summary && (summary.attention > 0 || attentionSections.length > 0) ? (
            <div
              role="status"
              className="border-warning/35 bg-warning-soft text-warning-ink flex flex-col gap-1 rounded-lg border px-3 py-2 text-[13px]"
            >
              <span className="flex items-center gap-2">
                <TriangleAlertIcon className="size-4 shrink-0" aria-hidden="true" />
                {summary.attention} resources are stale or unavailable. {attentionSections.length} sections need
                attention.
              </span>
              {attentionSections.length > 0 ? (
                <span>
                  Sections needing attention:{' '}
                  {attentionSections
                    .map(
                      (section) =>
                        `${inventorySectionKindLabels[section.kind]} (${section.state}${section.reason ? `: ${section.reason}` : ''})`,
                    )
                    .join(' · ')}
                </span>
              ) : null}
            </div>
          ) : null}
          <section aria-label="NATS inventory" className="border-border bg-card overflow-hidden rounded-lg border">
            <div className="border-border flex flex-wrap items-center justify-between gap-3 border-b p-3">
              <div className="overflow-x-auto">
                <Segmented<NatsInventorySection>
                  label="Inventory section"
                  size="sm"
                  value={section}
                  options={(Object.keys(sectionLabels) as NatsInventorySection[]).map((value) => ({
                    value,
                    label: sectionLabels[value],
                    count:
                      value === 'all'
                        ? resources.length
                        : resources.filter((resource) => natsInventorySection(resource) === value).length,
                  }))}
                  onChange={setSection}
                />
              </div>
              <Input
                aria-label="Search NATS inventory"
                placeholder="Search name, id, scope or state"
                value={search}
                onChange={(event) => setSearch(event.target.value)}
                className="sm:max-w-64"
              />
            </div>
            {visible.length === 0 ? (
              <TableEmptyState
                title={resources.length === 0 ? 'No NATS inventory yet' : 'No matching resources'}
                message={
                  resources.length === 0
                    ? attentionSections.length > 0
                      ? `Sections needing attention: ${attentionSections
                          .map(
                            (section) =>
                              `${inventorySectionKindLabels[section.kind]} (${section.state}${section.reason ? `: ${section.reason}` : ''})`,
                          )
                          .join(' · ')}`
                      : 'The Console server returned no read-only resources for this environment.'
                    : 'Try another search or choose a different inventory section.'
                }
              />
            ) : (
              <Table aria-label="NATS inventory" className="min-w-[900px]">
                <TableHeader>
                  <TableRow>
                    <TableHead>Resource</TableHead>
                    <TableHead>Kind</TableHead>
                    <TableHead>Scope</TableHead>
                    <TableHead>State</TableHead>
                    <TableHead>Evidence</TableHead>
                  </TableRow>
                </TableHeader>
                <TableBody>
                  {visible.map((resource) => (
                    <ResourceRow key={resource.id} resource={resource} />
                  ))}
                </TableBody>
              </Table>
            )}
            <TableFooter shown={visible.length} total={resources.length} noun="resource" />
          </section>
        </>
      )}
      <p className="text-muted-foreground flex items-center gap-2 text-xs">
        <RadioIcon className="size-3.5 shrink-0" aria-hidden="true" />
        Inventory generated {inventory ? inventory.generatedAt.toISOString() : 'while loading'}
      </p>
    </div>
  );
}
