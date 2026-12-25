import { board } from '@trogonai/proto';
import { useEffect, useMemo, useRef, useState } from 'react';

import { FaultAlert } from '@/components/fault-alert';
import { NativeSelect } from '@/components/field';
import { PageHeader } from '@/components/page-header';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { Skeleton } from '@/components/ui/skeleton';

import { BulkBar } from './bulk-bar';
import { Composer } from './composer';
import { DashboardDialog } from './dashboard';
import { DuplicateDialog } from './duplicate-dialog';
import { boardFieldDefinitions, tenantDefinitions } from './fields';
import { FormsDialog } from './forms';
import { BoardColumns, IssueRows, visibleColumns } from './issue-board';
import {
  activeSteps,
  columnsOf,
  defaultViewOptions,
  isDuplicateStep,
  optionsOf,
  searchText,
  sortOf,
  sortTokens,
  stepOptions,
  swimlaneValue,
  withSort,
  type Column,
  type SortToken,
  type ViewOptions,
} from './model';
import { useChangeStep } from './mutations';
import {
  useDefinitionsQuery,
  useMetadataQuery,
  useRepositoryBoardQuery,
  useSearchIssuesQuery,
  useViewsQuery,
  useWorkflowQuery,
} from './queries';
import { SaveViewDialog, sameView, usePinBlock, usePinView, ViewOptionsDialog, ViewsSidebar } from './views';

type Issue = board.Issue;

const SORTS: Record<SortToken | '', string> = {
  '': 'Default order',
  'created-desc': 'Newest first',
  'created-asc': 'Oldest first',
  'updated-desc': 'Recently updated',
  'updated-asc': 'Least recently updated',
};

export function IssuesBoard({
  boardId,
  onOpenIssue,
  deleted,
}: {
  boardId: string;
  onOpenIssue: (boardId: string, issueId: string) => void;
  /** The number of an issue just deleted from its detail page, announced on return. */
  deleted?: string;
}) {
  const newIssue = useRef<HTMLButtonElement>(null);
  useEffect(() => {
    if (deleted) newIssue.current?.focus();
  }, [deleted]);
  const [draft, setDraft] = useState('');
  const [query, setQuery] = useState('');
  const [layout, setLayout] = useState<'board' | 'list'>('board');
  const [options, setOptions] = useState<ViewOptions>(defaultViewOptions);
  const [activeView, setActiveView] = useState<board.IssueView>();
  const [selected, setSelected] = useState<ReadonlySet<string>>(new Set());
  const [composer, setComposer] = useState(false);
  const [saving, setSaving] = useState(false);
  const [viewOptions, setViewOptions] = useState(false);
  const [dashboard, setDashboard] = useState(false);
  const [forms, setForms] = useState(false);
  const [duplicate, setDuplicate] = useState<{ issue: Issue; stepId: string }>();

  const workflow = useWorkflowQuery(boardId);
  const views = useViewsQuery(boardId);
  // The listed copy carries the latest revision and pin state of the active view.
  const currentView = activeView && (views.data?.find((view) => sameView(view, activeView)) ?? activeView);
  const pinView = usePinView(boardId);
  const pinBlock = usePinBlock(boardId)(currentView);
  const filter = currentView?.filter;
  const board_ = useRepositoryBoardQuery(boardId, query, filter);
  const search = useSearchIssuesQuery(boardId, query, layout === 'list', filter);
  const definitions = useDefinitionsQuery(boardId, '');
  const metadata = useMetadataQuery(boardId);
  const changeStep = useChangeStep(boardId);

  const steps = activeSteps(workflow.data);
  const columns: Column[] = useMemo(() => mergeColumns((board_.data?.pages ?? []).map(columnsOf)), [board_.data]);
  const listIssues = (search.data?.pages ?? []).flatMap((page) => page.issues);
  const shown = layout === 'board' ? columns.flatMap((column) => column.issues) : listIssues;
  const byId = new Map(shown.map((issue) => [issue.id, issue]));
  const selectedIssues = [...selected].map((id) => byId.get(id)).filter((issue): issue is Issue => Boolean(issue));
  const active = layout === 'board' ? board_ : search;
  const total =
    layout === 'board'
      ? visibleColumns(columns, options).reduce((sum, column) => sum + column.total, 0)
      : new Set(listIssues.map((issue) => issue.id)).size;
  const summary = `${total} ${total === 1 ? 'issue' : 'issues'}${layout === 'list' && search.hasNextPage ? ' loaded' : ''}`;
  const tenant = tenantDefinitions(definitions.data ?? []);
  const boardFields = boardFieldDefinitions(metadata.data ?? []);
  const multi = (list: typeof tenant.fields) => list.filter((field) => field.kind === 'multiSelect');
  const swimlaneChoices = [
    { value: 'none', label: 'None' },
    { value: 'milestone', label: 'Milestone' },
    { value: 'issueType', label: 'Issue type' },
    { value: 'channel', label: 'Channel' },
    ...multi(boardFields).map((field) => ({ value: `boardField:${field.id}`, label: field.name })),
    ...multi(tenant.fields).map((field) => ({ value: `tenantField:${field.id}`, label: `${field.name} (shared)` })),
  ];
  const current = swimlaneValue(options.swimlane);
  if (!swimlaneChoices.some((choice) => choice.value === current)) {
    swimlaneChoices.push({ value: current, label: 'Unavailable field' });
  }
  const laneField =
    options.swimlane.kind === 'boardField'
      ? boardFields.find((field) => field.id === (options.swimlane as { id: string }).id)
      : undefined;
  const laneTenant =
    options.swimlane.kind === 'tenantField'
      ? tenant.fields.find((field) => field.id === (options.swimlane as { id: string }).id)
      : undefined;
  // A board field needs its definition to map the saved ID to a name. Shared options retain their field ID.
  const laneUnavailable =
    (options.swimlane.kind === 'boardField' && metadata.isSuccess && !laneField) ||
    (options.swimlane.kind === 'tenantField' &&
      definitions.isSuccess &&
      !laneTenant &&
      !shown.some(
        (issue) => (issue.tenantSelectedOptions[(options.swimlane as { id: string }).id]?.options.length ?? 0) > 0,
      ));
  const swimlane = laneUnavailable ? ({ kind: 'none' } as const) : options.swimlane;
  const lanes = {
    boardFieldName: laneField?.name,
    boardFieldOrder: laneField?.options.map((o) => o.id),
    tenantFieldOrder:
      options.swimlane.kind === 'tenantField'
        ? tenant.fields.find((field) => field.id === (options.swimlane as { id: string }).id)?.options.map((o) => o.id)
        : undefined,
    // The names projected for this reader win over the definitions, as the Board page showed them.
    tenantOptionNames: new Map([
      ...tenant.fields.flatMap((field) => field.options.map((option) => [option.id, option.name] as const)),
      ...shown.flatMap((issue) =>
        Object.values(issue.tenantSelectedOptions).flatMap((selected) =>
          selected.options.map((option) => [option.id, option.name] as const),
        ),
      ),
    ]),
  };

  const toggle = (issue: Issue) =>
    setSelected((currentSet) => {
      const next = new Set(currentSet);
      if (next.has(issue.id)) next.delete(issue.id);
      else next.add(issue.id);
      return next;
    });

  const onStep = (issue: Issue, stepId: string) => {
    const step = steps.find((item) => item.id === stepId);
    if (!step) return;
    if (isDuplicateStep(step)) setDuplicate({ issue, stepId });
    else changeStep.mutate({ issue, stepId });
  };

  const actions = {
    selected,
    onToggle: toggle,
    onOpen: (issue: Issue) => onOpenIssue(boardId, issue.id),
    steps,
    stepChoices: stepOptions(steps, () => true),
    onStep,
    options,
  };

  const applyView = (view: board.IssueView | undefined) => {
    setActiveView(view);
    setSelected(new Set());
    if (!view) {
      setQuery('');
      setDraft('');
      setOptions(defaultViewOptions);
      return;
    }
    setQuery(view.query);
    setDraft(searchText(view.query));
    setLayout(view.layout === 'list' ? 'list' : 'board');
    setOptions(optionsOf(view.presentation));
  };

  const submit = (next: string) => {
    setSelected(new Set());
    setQuery(next);
  };

  return (
    <div className="flex flex-col gap-4">
      <PageHeader
        title="Issues"
        actions={
          <>
            <Button type="button" variant="outline" onClick={() => setDashboard(true)}>
              My issues
            </Button>
            <Button type="button" variant="outline" onClick={() => setForms(true)}>
              Issue forms
            </Button>
            <Button ref={newIssue} type="button" onClick={() => setComposer(true)}>
              New issue
            </Button>
          </>
        }
      />
      {deleted ? (
        <p role="status" className="text-[13px]">
          Deleted issue #{deleted}.
        </p>
      ) : null}
      <form
        role="search"
        className="flex flex-wrap items-center gap-2"
        onSubmit={(event) => {
          event.preventDefault();
          submit(withSort(draft, sortOf(query)));
        }}
      >
        <Input
          aria-label="Search issues"
          className="h-8 w-72"
          value={draft}
          onChange={(event) => setDraft(event.target.value)}
        />
        <Button type="submit" variant="outline">
          Search
        </Button>
        <NativeSelect
          label="Sort issues"
          className="w-48"
          value={sortOf(query)}
          options={(['', ...sortTokens] as const).map((token) => ({ value: token, label: SORTS[token] }))}
          onChange={(token) => submit(withSort(query, token as SortToken | ''))}
        />
        <NativeSelect
          label="Layout"
          className="w-28"
          value={layout}
          options={[
            { value: 'board', label: 'Board' },
            { value: 'list', label: 'List' },
          ]}
          onChange={(next) => {
            setSelected(new Set());
            setLayout(next);
          }}
        />
        <Button type="button" variant="outline" onClick={() => setViewOptions(true)}>
          View options
        </Button>
        <Button type="button" variant="outline" onClick={() => setSaving(true)}>
          Save view
        </Button>
        {currentView ? (
          <Button
            type="button"
            variant="outline"
            aria-pressed={currentView.pinned}
            disabled={pinView.isPending || Boolean(pinBlock)}
            title={pinBlock}
            onClick={() => pinView.mutate(currentView, { onSuccess: setActiveView })}
          >
            {currentView.pinned ? 'Unpin view' : 'Pin view'}
          </Button>
        ) : null}
      </form>
      <div className="flex gap-4">
        <ViewsSidebar boardId={boardId} views={views.data ?? []} active={currentView} onSelect={applyView} />
        <div className="flex min-w-0 flex-1 flex-col gap-3">
          <BulkBar boardId={boardId} selected={selectedIssues} steps={steps} onDone={() => setSelected(new Set())} />
          {changeStep.error ? <FaultAlert error={changeStep.error} /> : null}
          {pinView.error ? <FaultAlert error={pinView.error} /> : null}
          {active.error ? <FaultAlert error={active.error} /> : null}
          {active.isPending ? null : (
            <p role="status" aria-label="Issue count" className="text-muted-foreground text-xs">
              {summary}
            </p>
          )}
          {active.isPending ? (
            <div role="status" aria-busy="true">
              <span className="sr-only">Loading issues</span>
              <Skeleton className="h-40 w-full" />
            </div>
          ) : layout === 'board' ? (
            <>
              {laneUnavailable ? (
                <p role="status" className="text-muted-foreground text-[13px]">
                  Saved swimlane field is unavailable.
                </p>
              ) : null}
              <BoardColumns columns={columns} swimlane={swimlane} lanes={lanes} actions={actions} />
            </>
          ) : (
            <IssueRows issues={listIssues} actions={actions} />
          )}
          {active.hasNextPage ? (
            <Button
              type="button"
              variant="outline"
              className="w-fit"
              disabled={active.isFetchingNextPage}
              onClick={() => void active.fetchNextPage()}
            >
              Load more issues
            </Button>
          ) : null}
        </div>
      </div>
      <Composer
        boardId={boardId}
        steps={steps}
        open={composer}
        onOpenChange={setComposer}
        onCreated={(issue) => onOpenIssue(boardId, issue.id)}
      />
      <SaveViewDialog
        boardId={boardId}
        open={saving}
        onOpenChange={setSaving}
        view={currentView}
        query={query}
        layout={layout}
        options={options}
        onSaved={setActiveView}
      />
      <ViewOptionsDialog
        open={viewOptions}
        onOpenChange={setViewOptions}
        columns={columns}
        options={options}
        onChange={setOptions}
        swimlaneChoices={swimlaneChoices}
      />
      <DashboardDialog open={dashboard} onOpenChange={setDashboard} onOpenIssue={onOpenIssue} />
      <FormsDialog
        boardId={boardId}
        open={forms}
        onOpenChange={setForms}
        onCreated={(issue) => onOpenIssue(boardId, issue.id)}
      />
      <DuplicateDialog
        open={Boolean(duplicate)}
        issueLabel={duplicate ? `#${duplicate.issue.number}` : ''}
        pending={changeStep.isPending}
        error={changeStep.error}
        onCancel={() => setDuplicate(undefined)}
        onConfirm={(canonical) => {
          if (!duplicate) return;
          changeStep.mutate(
            { issue: duplicate.issue, stepId: duplicate.stepId, duplicateOfIssueId: canonical },
            { onSuccess: () => setDuplicate(undefined) },
          );
        }}
      />
    </div>
  );
}

/** Pages append to each column; later pages repeat the columns, so merge by key. */
function mergeColumns(pages: readonly Column[][]): Column[] {
  const merged = new Map<string, Column>();
  for (const page of pages) {
    for (const column of page) {
      const existing = merged.get(column.key);
      merged.set(column.key, existing ? { ...column, issues: [...existing.issues, ...column.issues] } : column);
    }
  }
  return [...merged.values()];
}
