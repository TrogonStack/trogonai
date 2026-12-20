import type { ColumnDef } from '@tanstack/react-table';
import { board } from '@trogonai/proto';
import { useState } from 'react';

import { DataTable, TableEmptyState, TableFooter, TableSkeleton } from '@/components/data-table';
import { FaultAlert } from '@/components/fault-alert';
import { PageHeader } from '@/components/page-header';
import { Badge } from '@/components/ui/badge';
import { Input } from '@/components/ui/input';

import { useIssuesQuery } from './queries';

const statusLabel = (status: board.IssueStatus) =>
  (board.IssueStatus[status] ?? 'UNSPECIFIED').toLowerCase().replaceAll('_', ' ');

const columns: ColumnDef<board.Issue>[] = [
  {
    accessorKey: 'number',
    header: 'Issue',
    cell: ({ row }) => <span className="text-muted-foreground font-mono text-xs">#{String(row.original.number)}</span>,
  },
  {
    accessorKey: 'title',
    header: 'Title',
    cell: ({ row }) => (
      <div className="flex max-w-xl flex-col gap-1">
        <span className="truncate text-[13px] font-medium">{row.original.title}</span>
        {row.original.labels.length > 0 ? (
          <span className="flex flex-wrap gap-1">
            {row.original.labels.map((label) => (
              <Badge key={label} variant="outline">
                {label}
              </Badge>
            ))}
          </span>
        ) : null}
      </div>
    ),
  },
  {
    id: 'status',
    header: 'Status',
    accessorFn: (row) => statusLabel(row.status),
    cell: ({ row }) => <Badge variant="outline">{statusLabel(row.original.status)}</Badge>,
  },
  {
    id: 'assignees',
    header: 'Assignees',
    accessorFn: (row) => row.assignees.join(', '),
    cell: ({ row }) => (
      <span className="text-muted-foreground text-xs">{row.original.assignees.join(', ') || 'Unassigned'}</span>
    ),
  },
];

export function IssueList({ boardId }: { boardId: string }) {
  const query = useIssuesQuery(boardId);
  const [search, setSearch] = useState('');
  const rows = query.data ?? [];
  const needle = search.trim().toLowerCase();
  const filtered = needle ? rows.filter((row) => `#${row.number} ${row.title}`.toLowerCase().includes(needle)) : rows;
  return (
    <div className="flex flex-col gap-6">
      <PageHeader eyebrow="Board" title="Issues" />
      {query.error ? (
        <FaultAlert error={query.error} title="Could not load issues" />
      ) : query.isPending ? (
        <TableSkeleton label="Loading issues" />
      ) : (
        <DataTable
          data={filtered}
          columns={columns}
          onOpen={() => undefined}
          toolbar={
            <Input
              aria-label="Search issues"
              placeholder="Search number or title…"
              value={search}
              onChange={(event) => setSearch(event.target.value)}
            />
          }
          empty={
            <TableEmptyState
              title={rows.length ? 'No matching issues' : 'No issues yet'}
              message={rows.length ? 'Try another search.' : 'Issues created on this board appear here.'}
            />
          }
          footer={<TableFooter shown={filtered.length} total={rows.length} noun="issue" />}
        />
      )}
    </div>
  );
}
