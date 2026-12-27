import { Link } from '@tanstack/react-router';
import { SearchIcon } from 'lucide-react';
import { useState } from 'react';

import { CountTag } from '@/components/count-tag';
import { Input } from '@/components/ui/input';
import { Skeleton } from '@/components/ui/skeleton';
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from '@/components/ui/table';
import { Tabs, TabsList, TabsTrigger } from '@/components/ui/tabs';

import { itemKindLabels } from '../domain/labels';
import {
  filterEntries,
  tabCounts,
  vaultTabLabels,
  vaultTabs,
  type VaultItemListEntry,
  type VaultTab,
} from '../domain/view';
import { ItemKindLabel, ItemLifecycleBadge, itemKindIcons } from './badges';

function ItemRow({ entry }: { entry: VaultItemListEntry }) {
  const Icon = itemKindIcons[entry.kind];
  return (
    <TableRow>
      <TableCell>
        <Link
          to="/agent-vault/items/$itemId"
          params={{ itemId: entry.itemId }}
          className="flex min-w-0 items-center gap-3 hover:underline"
        >
          <Icon className="text-muted-foreground size-4 shrink-0" aria-hidden="true" />
          <span className="flex min-w-0 flex-col">
            <span className="truncate text-[13px] font-medium">{entry.label}</span>
            {entry.secondary ? (
              <span className="text-muted-foreground truncate font-mono text-xs">{entry.secondary}</span>
            ) : null}
          </span>
        </Link>
      </TableCell>
      <TableCell>
        <ItemKindLabel kind={entry.kind} />
      </TableCell>
      <TableCell className="text-muted-foreground max-w-64 truncate text-[13px]">{entry.usageHint || '-'}</TableCell>
      <TableCell>
        <ItemLifecycleBadge lifecycle={entry.lifecycle} />
      </TableCell>
    </TableRow>
  );
}

export function ItemListSkeleton() {
  return (
    <div role="status" aria-busy="true" className="flex flex-col gap-2">
      <span className="sr-only">Loading vault items</span>
      <Skeleton className="h-10 w-full" />
      <Skeleton className="h-12 w-full" />
      <Skeleton className="h-12 w-full" />
    </div>
  );
}

export function ItemList({ entries }: { entries: readonly VaultItemListEntry[] }) {
  const [tab, setTab] = useState<VaultTab>('all');
  const [search, setSearch] = useState('');
  const counts = tabCounts(entries);
  const shown = filterEntries(entries, tab, search);

  return (
    <div className="flex flex-col gap-3">
      <Tabs value={tab} onValueChange={(value) => setTab(value as VaultTab)}>
        <TabsList aria-label="Item kinds">
          {vaultTabs.map((value) => (
            <TabsTrigger key={value} value={value}>
              {vaultTabLabels[value]}
              <CountTag count={counts[value]} />
            </TabsTrigger>
          ))}
        </TabsList>
      </Tabs>
      <div className="relative max-w-sm">
        <SearchIcon
          className="text-muted-foreground pointer-events-none absolute top-2 left-2.5 size-4"
          aria-hidden="true"
        />
        <Input
          type="search"
          aria-label="Search items"
          placeholder="Search items"
          value={search}
          onChange={(event) => setSearch(event.target.value)}
          className="h-8 pl-8"
        />
      </div>
      {shown.length === 0 ? (
        <p className="text-muted-foreground text-[13px]">
          {entries.length === 0
            ? 'Nothing is stored yet. Add a login, card, contact info or environment secret.'
            : tab === 'all'
              ? 'No items match the search.'
              : `No ${itemKindLabels[tab].toLowerCase()} items match.`}
        </p>
      ) : (
        <div className="border-border bg-card overflow-hidden rounded-lg border">
          <Table aria-label="Vault items">
            <TableHeader>
              <TableRow className="hover:bg-transparent">
                <TableHead>Item</TableHead>
                <TableHead>Kind</TableHead>
                <TableHead>Hint</TableHead>
                <TableHead>Status</TableHead>
              </TableRow>
            </TableHeader>
            <TableBody>
              {shown.map((entry) => (
                <ItemRow key={entry.itemId} entry={entry} />
              ))}
            </TableBody>
          </Table>
        </div>
      )}
    </div>
  );
}
