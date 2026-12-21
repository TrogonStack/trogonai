import { create } from '@bufbuild/protobuf';
import { useInfiniteQuery, useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { board } from '@trogonai/proto';
import { Trash2Icon } from 'lucide-react';
import { useState } from 'react';

import { ConfirmDialog } from '@/components/confirm-dialog';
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

interface Search {
  readonly scope: number;
  readonly query: string;
  // The saved filter of the selected view, which this dialog keeps but does not edit.
  readonly filter?: board.IssueFilter;
  readonly filterOf?: string;
}

const EVERYTHING: Search = { scope: board.IssueInboxScope.ALL, query: '' };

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
  const [search, setSearch] = useState<Search>(EVERYTHING);
  const [name, setName] = useState('');
  const [description, setDescription] = useState('');
  const [icon, setIcon] = useState('');
  const [notice, setNotice] = useState<string>();
  const [confirming, setConfirming] = useState(false);

  const views = useQuery({
    queryKey: issueKeys.dashboard(),
    enabled: open,
    queryFn: async ({ signal }) => (await client.listIssueViews({ boardId: '' }, { signal })).views,
  });
  // Opening the dialog lists every issue the reader can see, as the Board page did.
  const results = useInfiniteQuery({
    queryKey: [...issueKeys.dashboard(), 'results', search.scope, search.query, search.filterOf ?? ''],
    enabled: open,
    initialPageParam: undefined as string | undefined,
    queryFn: ({ signal, pageParam }) =>
      client.discoverIssues(
        {
          inbox: search.scope,
          query: search.query,
          ...(search.filter ? { filter: search.filter } : {}),
          pageSize: PAGE_SIZE,
          ...(pageParam ? { pageToken: pageParam } : {}),
        },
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
          description,
          icon: icon.trim(),
          layout: view?.layout || 'list',
          inbox: scope,
          ...(view?.filter ? { filter: view.filter } : {}),
          ifRevision: view?.revision ?? 0n,
        }),
      ),
    onSuccess: (saved) => {
      select(saved);
      setNotice('Personal view saved.');
      void refresh();
    },
  });
  // The server names the copy, so it reads "Copy of" the source like every other client.
  const duplicate = useMutation({
    mutationFn: (source: board.IssueView) =>
      client.duplicateDashboardView({
        sourceViewId: source.viewId,
        ifRevision: source.revision,
        newViewId: newId('dash'),
      }),
    onSuccess: (saved) => {
      select(saved);
      setNotice('Personal view duplicated.');
      void refresh();
    },
  });
  const remove = useMutation({
    mutationFn: (source: board.IssueView) =>
      client.deleteIssueView({ boardId: '', scope: '', viewId: source.viewId, ifRevision: source.revision }),
    onSuccess: () => {
      setConfirming(false);
      reset();
      void refresh();
    },
  });

  function select(next: board.IssueView) {
    setView(next);
    setName(next.name);
    setDescription(next.description ?? '');
    setIcon(next.icon ?? '');
    setDraft(next.query);
    setScope(next.inbox || board.IssueInboxScope.ALL);
    setSearch({
      scope: next.inbox || board.IssueInboxScope.ALL,
      query: next.query,
      ...(next.filter ? { filter: next.filter, filterOf: `${next.viewId}@${next.revision}` } : {}),
    });
    setNotice(undefined);
  }
  function reset() {
    setView(undefined);
    setName('');
    setDescription('');
    setIcon('');
    setDraft('');
    setScope(board.IssueInboxScope.ALL);
    setSearch(EVERYTHING);
    setNotice(undefined);
    // A reset reloads the results even when the search is already everything, as the Board page did.
    void queryClient.invalidateQueries({ queryKey: [...issueKeys.dashboard(), 'results'] });
  }

  const found = (results.data?.pages ?? []).flatMap((page) => page.issues);
  const failure = views.error ?? results.error ?? save.error ?? duplicate.error;
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="max-h-[90vh] overflow-y-auto sm:max-w-2xl">
        <DialogHeader>
          <DialogTitle>My issues</DialogTitle>
          <DialogDescription>Search issues across every board you can read.</DialogDescription>
        </DialogHeader>
        {failure ? <FaultAlert error={failure} /> : null}
        {notice ? (
          <p role="status" className="text-muted-foreground text-sm">
            {notice}
          </p>
        ) : null}
        <div className="flex flex-wrap gap-1.5">
          <ul className="contents" aria-label="Saved dashboard views">
            {(views.data ?? []).map((item) => (
              <li key={item.viewId} className="contents">
                <Button
                  type="button"
                  size="sm"
                  aria-label={item.name}
                  title={item.description || undefined}
                  aria-description={item.description || undefined}
                  aria-pressed={view?.viewId === item.viewId}
                  variant={view?.viewId === item.viewId ? 'secondary' : 'outline'}
                  onClick={() => select(item)}
                >
                  {item.icon ? <span aria-hidden="true">{item.icon}</span> : null}
                  {item.name}
                </Button>
              </li>
            ))}
          </ul>
          <Button type="button" size="sm" variant="ghost" onClick={reset}>
            New view
          </Button>
        </div>
        <form
          className="flex flex-wrap items-end gap-2"
          onSubmit={(event) => {
            event.preventDefault();
            setSearch({ ...search, scope, query: draft });
          }}
        >
          <NativeSelect label="Inbox scope" className="w-40" value={scope} options={SCOPES} onChange={setScope} />
          <TextField id="dash-search" label="Search all boards" className="w-64" value={draft} onChange={setDraft} />
          <Button type="submit">Find issues</Button>
        </form>
        <div className="flex flex-wrap items-end gap-2">
          <TextField id="dash-name" label="View name" className="w-56" value={name} onChange={setName} />
          <TextField
            id="dash-description"
            label="View description"
            className="w-56"
            value={description}
            onChange={setDescription}
          />
          <TextField id="dash-icon" label="View icon" className="w-24" value={icon} onChange={setIcon} />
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
              <Button
                type="button"
                variant="outline"
                disabled={duplicate.isPending}
                onClick={() => duplicate.mutate(view)}
              >
                Duplicate view
              </Button>
              <Button type="button" variant="outline" onClick={() => setConfirming(true)}>
                Delete personal view
              </Button>
              <ConfirmDialog
                open={confirming}
                onOpenChange={(next) => {
                  if (!next) remove.reset();
                  setConfirming(next);
                }}
                icon={<Trash2Icon />}
                title="Delete this personal view?"
                description={`${view.name} will be deleted. Issues it found are not changed.`}
                confirmLabel="Delete view"
                onConfirm={() => remove.mutate(view)}
              >
                {remove.error ? <FaultAlert error={remove.error} /> : null}
              </ConfirmDialog>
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
        {results.isSuccess && found.length === 0 ? (
          <p className="text-muted-foreground text-sm">No issues found.</p>
        ) : null}
        {results.hasNextPage ? (
          <Button
            type="button"
            variant="outline"
            className="w-fit"
            disabled={results.isFetchingNextPage}
            onClick={() => void results.fetchNextPage()}
          >
            More issues
          </Button>
        ) : null}
      </DialogContent>
    </Dialog>
  );
}
