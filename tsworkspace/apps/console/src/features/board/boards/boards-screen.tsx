import { useNavigate } from '@tanstack/react-router';
import { useState, type FormEvent } from 'react';

import { TableSkeleton } from '@/components/data-table';
import { FaultAlert } from '@/components/fault-alert';
import { PageHeader } from '@/components/page-header';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';

import { DashboardDialog } from '../issues/dashboard';
import { useBoardsQuery } from './queries';

export function BoardsScreen() {
  const query = useBoardsQuery();
  const navigate = useNavigate();
  const [boardId, setBoardId] = useState('');
  const [dashboard, setDashboard] = useState(false);
  const open = (id: string) => void navigate({ to: '/boards/$boardId/issues', params: { boardId: id } });
  const submit = (event: FormEvent) => {
    event.preventDefault();
    const id = boardId.trim();
    if (id) open(id);
  };
  const boards = query.data ?? [];
  return (
    <div className="flex flex-col gap-6">
      <PageHeader
        eyebrow="Board"
        title="Boards"
        description="Open a board to work its issues and automation."
        actions={
          <Button type="button" variant="outline" onClick={() => setDashboard(true)}>
            Open my issues
          </Button>
        }
      />
      <DashboardDialog
        open={dashboard}
        onOpenChange={setDashboard}
        onOpenIssue={(board, issueId) =>
          void navigate({ to: '/boards/$boardId/issues/$issueId', params: { boardId: board, issueId } })
        }
      />
      <form onSubmit={submit} className="flex flex-wrap items-end gap-2">
        <div className="flex flex-col gap-1.5">
          <Label htmlFor="board-id">Board id</Label>
          <Input
            id="board-id"
            className="w-72 font-mono"
            value={boardId}
            onChange={(event) => setBoardId(event.target.value)}
          />
        </div>
        <Button type="submit" disabled={boardId.trim() === ''}>
          Open board
        </Button>
      </form>
      {query.error ? (
        <FaultAlert error={query.error} title="Could not load boards" />
      ) : query.isPending ? (
        <TableSkeleton label="Loading boards" />
      ) : boards.length === 0 ? (
        <p className="text-muted-foreground text-[13px]">No boards yet.</p>
      ) : (
        <ul aria-label="Boards" className="border-border bg-card divide-border divide-y rounded-lg border">
          {boards.map((entry) => (
            <li key={entry.id}>
              <button
                type="button"
                className="hover:bg-foreground/5 flex w-full items-center justify-between gap-3 px-4 py-3 text-left text-[13px]"
                onClick={() => open(entry.id)}
              >
                <span className="font-medium">{entry.name || entry.id}</span>
                <span className="text-muted-foreground font-mono text-xs">{entry.id}</span>
              </button>
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}
