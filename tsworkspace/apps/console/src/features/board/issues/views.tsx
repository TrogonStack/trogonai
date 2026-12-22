import { create } from '@bufbuild/protobuf';
import { useMutation, useQueryClient } from '@tanstack/react-query';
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

export function useSaveView(boardId: string) {
  const client = useBoardClient();
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: (request: Parameters<typeof create<typeof board.SaveIssueViewRequestSchema>>[1]) =>
      client.saveIssueView(create(board.SaveIssueViewRequestSchema, { boardId, ...request })),
    onSettled: () => queryClient.invalidateQueries({ queryKey: issueKeys.views(boardId) }),
  });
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
  activeId,
  onSelect,
}: {
  boardId: string;
  views: readonly board.IssueView[];
  activeId: string;
  onSelect: (view: board.IssueView | undefined) => void;
}) {
  const [collapsed, setCollapsed] = useState(false);
  const [pending, setPending] = useState<board.IssueView>();
  const pin = usePinView(boardId);
  const remove = useDeleteView(boardId);
  const pinned = views.filter((view) => view.pinned);
  const other = views.filter((view) => !view.pinned);
  const item = (view: board.IssueView) => (
    <li key={`${view.scope}:${view.viewId}`} className="flex items-center gap-1">
      <Button
        type="button"
        variant={activeId === view.viewId ? 'secondary' : 'ghost'}
        size="sm"
        className="min-w-0 flex-1 justify-start"
        aria-label={collapsed ? view.name : undefined}
        aria-pressed={activeId === view.viewId}
        onClick={() => onSelect(view)}
      >
        {collapsed ? initials(view.name) : view.name}
      </Button>
      {collapsed ? null : (
        <>
          <Button
            type="button"
            variant="ghost"
            size="xs"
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
            variant={activeId === '' ? 'secondary' : 'ghost'}
            size="sm"
            className="w-full justify-start"
            aria-pressed={activeId === ''}
            aria-label={collapsed ? 'All issues' : undefined}
            onClick={() => onSelect(undefined)}
          >
            {collapsed ? 'All' : 'All issues'}
          </Button>
        </li>
        {pinned.map(item)}
        {other.map(item)}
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
          if (pending) remove.mutate(pending, { onSuccess: () => activeId === pending.viewId && onSelect(undefined) });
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
  query,
  layout,
  options,
  onSaved,
}: {
  boardId: string;
  open: boolean;
  onOpenChange: (open: boolean) => void;
  query: string;
  layout: 'board' | 'list';
  options: ViewOptions;
  onSaved: (view: board.IssueView) => void;
}) {
  const [name, setName] = useState('');
  const [scope, setScope] = useState<'personal' | 'shared'>('personal');
  const save = useSaveView(boardId);
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>Save view</DialogTitle>
          <DialogDescription>Keep this search, layout and card options.</DialogDescription>
        </DialogHeader>
        <TextField id="view-name" label="View name" value={name} onChange={setName} />
        <NativeSelect
          label="View scope"
          value={scope}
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
                  scope,
                  viewId: newId('view'),
                  name: name.trim(),
                  query,
                  layout,
                  ifRevision: 0n,
                  presentation: presentationOf(options),
                },
                {
                  onSuccess: (view) => {
                    setName('');
                    onSaved(view);
                    onOpenChange(false);
                  },
                },
              )
            }
          >
            Save view
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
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
