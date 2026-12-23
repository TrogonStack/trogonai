import { create } from '@bufbuild/protobuf';
import { useMutation, useMutationState, useQueryClient } from '@tanstack/react-query';
import { board } from '@trogonai/proto';
import { ChevronLeftIcon, ChevronRightIcon } from 'lucide-react';
import { useState } from 'react';

import { ConfirmDialog } from '@/components/confirm-dialog';
import { FaultAlert } from '@/components/fault-alert';
import { NativeSelect, TextField } from '@/components/field';
import { Button } from '@/components/ui/button';
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog';

import { useBoardClient } from '../context';
import { newId, parseSwimlane, presentationOf, swimlaneValue, type ViewOptions } from './model';
import { issueKeys } from './queries';

const saveViewKey = (boardId: string) => [...issueKeys.views(boardId), 'save'];

export function useSaveView(boardId: string) {
  const client = useBoardClient();
  const queryClient = useQueryClient();
  return useMutation({
    mutationKey: saveViewKey(boardId),
    mutationFn: (request: Parameters<typeof create<typeof board.SaveIssueViewRequestSchema>>[1]) =>
      client.saveIssueView(create(board.SaveIssueViewRequestSchema, { boardId, ...request })),
    // The listed copy carries the revision the next change is sent against, so it follows the answer at once.
    onSuccess: (saved) =>
      queryClient.setQueryData<board.IssueView[]>(issueKeys.views(boardId), (views) =>
        views?.map((view) => (sameView(view, saved) ? saved : view)),
      ),
    onSettled: () => queryClient.invalidateQueries({ queryKey: issueKeys.views(boardId) }),
  });
}

/** Why a view cannot be pinned yet. A save outlives its dialog, and pinning at the revision it replaces would race it. */
export function usePinBlock(boardId: string): (view: board.IssueView | undefined) => string | undefined {
  const saving = useMutationState({
    filters: { mutationKey: saveViewKey(boardId), status: 'pending' },
    select: (mutation) => mutation.state.variables as Pick<board.IssueView, 'scope' | 'viewId'> | undefined,
  });
  return (view) =>
    saving.some((request) => sameView(request, view)) ? 'Wait for the view to finish saving' : undefined;
}

export function usePinView(boardId: string) {
  const client = useBoardClient();
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: (view: board.IssueView) =>
      client.setIssueViewPin({
        boardId,
        scope: view.scope,
        viewId: view.viewId,
        ifRevision: view.revision,
        pinned: !view.pinned,
      }),
    // The rail follows the answer at once instead of waiting for the list to reload.
    onSuccess: (changed) =>
      queryClient.setQueryData<board.IssueView[]>(issueKeys.views(boardId), (views) =>
        views?.map((view) => (sameView(view, changed) ? changed : view)),
      ),
    onSettled: () => queryClient.invalidateQueries({ queryKey: issueKeys.views(boardId) }),
  });
}

export function useDeleteView(boardId: string) {
  const client = useBoardClient();
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: (view: board.IssueView) =>
      client.deleteIssueView({ boardId, scope: view.scope, viewId: view.viewId, ifRevision: view.revision }),
    onSettled: () => queryClient.invalidateQueries({ queryKey: issueKeys.views(boardId) }),
  });
}

export function sameView(a: Pick<board.IssueView, 'scope' | 'viewId'> | undefined, b: typeof a): boolean {
  return Boolean(a && b && a.scope === b.scope && a.viewId === b.viewId);
}

const scopeName = (view: board.IssueView) => (view.scope === 'shared' ? 'Shared' : 'Personal');

const initials = (name: string) =>
  name
    .split(/\s+/)
    .map((part) => part[0] ?? '')
    .join('')
    .slice(0, 2)
    .toUpperCase();

export function ViewsSidebar({
  boardId,
  views,
  active,
  onSelect,
}: {
  boardId: string;
  views: readonly board.IssueView[];
  active: board.IssueView | undefined;
  onSelect: (view: board.IssueView | undefined) => void;
}) {
  const [collapsed, setCollapsed] = useState(false);
  const [pending, setPending] = useState<board.IssueView>();
  const pin = usePinView(boardId);
  const pinBlock = usePinBlock(boardId);
  const remove = useDeleteView(boardId);
  const pinned = views.filter((view) => view.pinned);
  const other = views.filter((view) => !view.pinned);
  const item = (view: board.IssueView) => (
    <li key={`${view.scope}:${view.viewId}`} className="flex items-center gap-1">
      <Button
        type="button"
        variant={sameView(active, view) ? 'secondary' : 'ghost'}
        size="sm"
        className="min-w-0 flex-1 justify-start"
        aria-label={view.name}
        title={`${scopeName(view)} view`}
        aria-pressed={sameView(active, view)}
        onClick={() => onSelect(view)}
      >
        {collapsed ? (
          initials(view.name)
        ) : (
          <>
            <span className="truncate">{view.name}</span>
            <span className="text-muted-foreground text-[11px] font-normal">{scopeName(view)}</span>
          </>
        )}
      </Button>
      {collapsed ? null : (
        <>
          <Button
            type="button"
            variant="ghost"
            size="xs"
            disabled={Boolean(pinBlock(view))}
            title={pinBlock(view)}
            onClick={() => pin.mutate(view)}
            aria-label={`${view.pinned ? 'Unpin' : 'Pin'} ${view.name}`}
          >
            {view.pinned ? 'Unpin' : 'Pin'}
          </Button>
          <Button
            type="button"
            variant="ghost"
            size="xs"
            onClick={() => setPending(view)}
            aria-label={`Delete ${view.name}`}
          >
            Delete
          </Button>
        </>
      )}
    </li>
  );
  return (
    <nav
      aria-label="Saved views"
      className="flex w-52 shrink-0 flex-col gap-2 data-[collapsed=true]:w-14"
      data-collapsed={collapsed}
    >
      <Button
        type="button"
        variant="ghost"
        size="xs"
        className="self-end"
        aria-label={collapsed ? 'Expand saved views' : 'Collapse saved views'}
        onClick={() => setCollapsed((value) => !value)}
      >
        {collapsed ? <ChevronRightIcon /> : <ChevronLeftIcon />}
      </Button>
      <ul className="flex flex-col gap-1">
        <li>
          <Button
            type="button"
            variant={active ? 'ghost' : 'secondary'}
            size="sm"
            className="w-full justify-start"
            aria-pressed={!active}
            aria-label={collapsed ? 'All issues' : undefined}
            onClick={() => onSelect(undefined)}
          >
            {collapsed ? 'All' : 'All issues'}
          </Button>
        </li>
        {pinned.map(item)}
        {/* The collapsed rail keeps only the pinned shortcuts. */}
        {collapsed ? null : other.map(item)}
      </ul>
      {pin.error || remove.error ? <FaultAlert error={pin.error ?? remove.error} /> : null}
      <ConfirmDialog
        open={Boolean(pending)}
        onOpenChange={(open) => !open && setPending(undefined)}
        icon={null}
        title="Delete saved view"
        description={`Delete ${pending?.name ?? ''}? This cannot be undone.`}
        confirmLabel="Delete view"
        onConfirm={() => {
          if (pending) remove.mutate(pending, { onSuccess: () => sameView(active, pending) && onSelect(undefined) });
          setPending(undefined);
        }}
      />
    </nav>
  );
}

export function SaveViewDialog({
  boardId,
  open,
  onOpenChange,
  view,
  query,
  layout,
  options,
  onSaved,
}: {
  boardId: string;
  open: boolean;
  onOpenChange: (open: boolean) => void;
  /** The active view; saving edits it in place at its revision instead of creating a new one. */
  view: board.IssueView | undefined;
  query: string;
  layout: 'board' | 'list';
  options: ViewOptions;
  onSaved: (view: board.IssueView) => void;
}) {
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>Save view</DialogTitle>
          <DialogDescription>
            {view
              ? `Update ${view.name} with this search, layout and card options.`
              : 'Keep this search, layout and card options.'}
          </DialogDescription>
        </DialogHeader>
        {open ? (
          <SaveViewForm
            // No revision here: a save updates it, and a remount would drop the callback that closes the dialog.
            key={view ? `${view.scope}:${view.viewId}` : 'new'}
            boardId={boardId}
            view={view}
            query={query}
            layout={layout}
            options={options}
            onSaved={(saved) => {
              onSaved(saved);
              onOpenChange(false);
            }}
          />
        ) : null}
      </DialogContent>
    </Dialog>
  );
}

function SaveViewForm({
  boardId,
  view,
  query,
  layout,
  options,
  onSaved,
}: {
  boardId: string;
  view: board.IssueView | undefined;
  query: string;
  layout: 'board' | 'list';
  options: ViewOptions;
  onSaved: (view: board.IssueView) => void;
}) {
  const [name, setName] = useState(view?.name ?? '');
  const [scope, setScope] = useState<'personal' | 'shared'>(view?.scope === 'shared' ? 'shared' : 'personal');
  const save = useSaveView(boardId);
  return (
    <>
      <TextField id="view-name" label="View name" value={name} onChange={setName} />
      <NativeSelect
        label="View scope"
        value={scope}
        disabled={Boolean(view)}
        options={[
          { value: 'personal', label: 'Personal' },
          { value: 'shared', label: 'Shared' },
        ]}
        onChange={setScope}
      />
      {save.error ? <FaultAlert error={save.error} /> : null}
      <DialogFooter>
        <Button
          type="button"
          disabled={!name.trim() || save.isPending}
          onClick={() =>
            save.mutate(
              {
                scope: view?.scope ?? scope,
                viewId: view?.viewId ?? newId('view'),
                name: name.trim(),
                query,
                layout,
                ifRevision: view?.revision ?? 0n,
                filter: view?.filter,
                inbox: view?.inbox,
                description: view?.description,
                icon: view?.icon,
                presentation: presentationOf(options),
              },
              { onSuccess: onSaved },
            )
          }
        >
          Save view
        </Button>
      </DialogFooter>
    </>
  );
}

export function ViewOptionsDialog({
  open,
  onOpenChange,
  columns,
  options,
  onChange,
  swimlaneChoices,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  columns: readonly { key: string; name: string; stepId?: string; baseStatus: number }[];
  options: ViewOptions;
  onChange: (options: ViewOptions) => void;
  swimlaneChoices: readonly { value: string; label: string }[];
}) {
  const hidden = (column: { stepId?: string; baseStatus: number }) =>
    column.stepId ? options.hiddenStepIds.includes(column.stepId) : options.hiddenStatuses.includes(column.baseStatus);
  const visibleCount = columns.filter((column) => !hidden(column)).length;
  const toggle = (column: { stepId?: string; baseStatus: number }, show: boolean) => {
    if (column.stepId) {
      const id = column.stepId;
      onChange({
        ...options,
        hiddenStepIds: show ? options.hiddenStepIds.filter((item) => item !== id) : [...options.hiddenStepIds, id],
      });
    } else {
      onChange({
        ...options,
        hiddenStatuses: show
          ? options.hiddenStatuses.filter((item) => item !== column.baseStatus)
          : [...options.hiddenStatuses, column.baseStatus],
      });
    }
  };
  const flag = (key: 'showLabels' | 'showAssignees' | 'showMilestone' | 'showIssueType', label: string) => (
    <label className="flex items-center gap-2 text-[13px]">
      <input
        type="checkbox"
        checked={options[key]}
        onChange={(event) => onChange({ ...options, [key]: event.target.checked })}
      />
      {label}
    </label>
  );
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>View options</DialogTitle>
          <DialogDescription>Choose the columns, swimlanes and card fields to show.</DialogDescription>
        </DialogHeader>
        <NativeSelect
          label="Swimlanes"
          value={swimlaneValue(options.swimlane)}
          options={swimlaneChoices}
          onChange={(value) => onChange({ ...options, swimlane: parseSwimlane(value) })}
        />
        <fieldset className="flex flex-col gap-1.5">
          <legend className="text-[13px] font-medium">Columns</legend>
          {columns.map((column) => (
            <label key={column.key} className="flex items-center gap-2 text-[13px]">
              <input
                type="checkbox"
                checked={!hidden(column)}
                disabled={!hidden(column) && visibleCount <= 1}
                onChange={(event) => toggle(column, event.target.checked)}
              />
              {column.name}
            </label>
          ))}
        </fieldset>
        <fieldset className="flex flex-col gap-1.5">
          <legend className="text-[13px] font-medium">Card fields</legend>
          {flag('showLabels', 'Labels')}
          {flag('showAssignees', 'Assignees')}
          {flag('showMilestone', 'Milestone')}
          {flag('showIssueType', 'Issue type')}
        </fieldset>
        <DialogFooter>
          <Button type="button" onClick={() => onOpenChange(false)}>
            Done
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
