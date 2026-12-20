import { create } from '@bufbuild/protobuf';
import { useInfiniteQuery, useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { board } from '@trogonai/proto';
import { useState } from 'react';

import { FaultAlert } from '@/components/fault-alert';
import { NativeSelect, TextField } from '@/components/field';
import { Button } from '@/components/ui/button';
import { Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle } from '@/components/ui/dialog';

import { useBoardClient } from '../context';
import { newId, PAGE_SIZE } from './model';
import { issueKeys } from './queries';

const SCOPES: readonly { value: number; label: string }[] = [
  { value: board.IssueInboxScope.ALL, label: 'All' },
  { value: board.IssueInboxScope.ASSIGNED, label: 'Assigned' },
  { value: board.IssueInboxScope.CREATED, label: 'Created' },
  { value: board.IssueInboxScope.MENTIONED, label: 'Mentioned' },
  { value: board.IssueInboxScope.SUBSCRIBED, label: 'Subscribed' },
];

// Dashboard views are personal views that belong to no board, so they use an empty board and scope.
export function DashboardDialog({
  open,
  onOpenChange,
  onOpenIssue,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  onOpenIssue: (boardId: string, issueId: string) => void;
}) {
  const client = useBoardClient();
  const queryClient = useQueryClient();
  const [view, setView] = useState<board.IssueView>();
  const [scope, setScope] = useState<number>(board.IssueInboxScope.ALL);
  const [draft, setDraft] = useState('');
  const [query, setQuery] = useState<string>();
  const [name, setName] = useState('');

  const views = useQuery({
    queryKey: issueKeys.dashboard(),
    enabled: open,
    queryFn: async ({ signal }) => (await client.listIssueViews({ boardId: '' }, { signal })).views,
  });
  const results = useInfiniteQuery({
    queryKey: [...issueKeys.dashboard(), 'results', scope, query],
    enabled: open && query !== undefined,
    initialPageParam: undefined as string | undefined,
    queryFn: ({ signal, pageParam }) =>
      client.discoverIssues(
        { inbox: scope, query: query ?? '', pageSize: PAGE_SIZE, ...(pageParam ? { pageToken: pageParam } : {}) },
        { signal },
      ),
    getNextPageParam: (last) => last.nextPageToken,
  });
  const refresh = () => queryClient.invalidateQueries({ queryKey: issueKeys.dashboard() });
  const save = useMutation({
    mutationFn: () =>
      client.saveIssueView(
        create(board.SaveIssueViewRequestSchema, {
          boardId: '',
          scope: '',
          viewId: view?.viewId ?? newId('dash'),
          name: name.trim(),
          query: draft,
          layout: 'list',
          inbox: scope,
          ifRevision: view?.revision ?? 0n,
        }),
      ),
    onSuccess: (saved) => {
      setView(saved);
      void refresh();
    },
  });
  const duplicate = useMutation({
    mutationFn: (source: board.IssueView) =>
      client.duplicateDashboardView({
        sourceViewId: source.viewId,
        ifRevision: source.revision,
        newViewId: newId('dash'),
        name: `${source.name} copy`,
      }),
    onSuccess: (saved) => {
      select(saved);
      void refresh();
    },
  });
  const remove = useMutation({
    mutationFn: (source: board.IssueView) =>
      client.deleteIssueView({ boardId: '', scope: '', viewId: source.viewId, ifRevision: source.revision }),
    onSuccess: () => {
      reset();
      void refresh();
    },
  });

  function select(next: board.IssueView) {
    setView(next);
    setName(next.name);
    setDraft(next.query);
    setScope(next.inbox || board.IssueInboxScope.ALL);
    setQuery(next.query);
  }
  function reset() {
    setView(undefined);
    setName('');
    setDraft('');
    setScope(board.IssueInboxScope.ALL);
    setQuery(undefined);
  }

  const found = (results.data?.pages ?? []).flatMap((page) => page.issues);
  const failure = views.error ?? results.error ?? save.error ?? duplicate.error ?? remove.error;
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="max-h-[90vh] overflow-y-auto sm:max-w-2xl">
        <DialogHeader>
          <DialogTitle>My issues</DialogTitle>
          <DialogDescription>Search issues across every board you can read.</DialogDescription>
        </DialogHeader>
        {failure ? <FaultAlert error={failure} /> : null}
        <div className="flex flex-wrap gap-1.5" role="list" aria-label="Saved dashboard views">
          {(views.data ?? []).map((item) => (
            <Button
              key={item.viewId}
              role="listitem"
              type="button"
              size="sm"
              variant={view?.viewId === item.viewId ? 'secondary' : 'outline'}
              onClick={() => select(item)}
            >
              {item.name}
            </Button>
          ))}
          <Button type="button" size="sm" variant="ghost" onClick={reset}>
            New view
          </Button>
        </div>
        <form
          className="flex flex-wrap items-end gap-2"
          onSubmit={(event) => {
            event.preventDefault();
            setQuery(draft);
          }}
        >
          <NativeSelect label="Inbox scope" className="w-40" value={scope} options={SCOPES} onChange={setScope} />
          <TextField id="dash-search" label="Search all boards" className="w-64" value={draft} onChange={setDraft} />
          <Button type="submit">Find issues</Button>
        </form>
        <div className="flex flex-wrap items-end gap-2">
          <TextField id="dash-name" label="View name" className="w-56" value={name} onChange={setName} />
          <Button
            type="button"
            variant="outline"
            disabled={!name.trim() || save.isPending}
            onClick={() => save.mutate()}
          >
            Save personal view
          </Button>
          {view ? (
            <>
              <Button type="button" variant="outline" onClick={() => duplicate.mutate(view)}>
                Duplicate view
              </Button>
              <Button type="button" variant="outline" onClick={() => remove.mutate(view)}>
                Delete personal view
              </Button>
            </>
          ) : null}
        </div>
        <ul className="flex flex-col gap-1">
          {found.map((item) => (
            <li key={`${item.boardId}:${item.issue?.id}`}>
              <Button
                type="button"
                variant="ghost"
                className="w-full justify-start"
                onClick={() => item.issue && (onOpenChange(false), onOpenIssue(item.boardId, item.issue.id))}
              >
                {item.boardName} #{String(item.issue?.number)} · {item.issue?.title}
              </Button>
            </li>
          ))}
        </ul>
        {query !== undefined && !results.isPending && found.length === 0 ? (
          <p className="text-muted-foreground text-sm">No issues found.</p>
        ) : null}
        {results.hasNextPage ? (
          <Button type="button" variant="outline" className="w-fit" onClick={() => void results.fetchNextPage()}>
            More issues
          </Button>
        ) : null}
      </DialogContent>
    </Dialog>
  );
}
