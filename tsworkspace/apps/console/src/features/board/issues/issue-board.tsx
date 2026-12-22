import { board } from '@trogonai/proto';

import { NativeSelect } from '@/components/field';
import { Badge } from '@/components/ui/badge';
import { cn } from '@/lib/utils';

import {
  groupLanes,
  statusName,
  stepOf,
  type Column,
  type LaneContext,
  type StatusOption,
  type Swimlane,
  type ViewOptions,
} from './model';

type Issue = board.Issue;

export interface BoardActions {
  readonly selected: ReadonlySet<string>;
  readonly onToggle: (issue: Issue) => void;
  readonly onOpen: (issue: Issue) => void;
  readonly steps: readonly board.BoardWorkflowStep[];
  readonly stepChoices: readonly StatusOption[];
  readonly onStep: (issue: Issue, stepId: string) => void;
  readonly options: ViewOptions;
}

function Card({ issue, actions }: { issue: Issue; actions: BoardActions }) {
  const { options } = actions;
  const current = stepOf(issue, actions.steps)?.id ?? '';
  return (
    <article className="border-border bg-card flex flex-col gap-1.5 rounded-md border p-2.5 text-[13px]">
      <div className="flex items-start gap-2">
        <input
          type="checkbox"
          aria-label={`Select #${issue.number}`}
          checked={actions.selected.has(issue.id)}
          onChange={() => actions.onToggle(issue)}
          className="mt-1"
        />
        <button
          type="button"
          className="min-w-0 flex-1 text-left hover:underline"
          onClick={() => actions.onOpen(issue)}
        >
          <span className="text-muted-foreground tabular-nums">#{String(issue.number)}</span> {issue.title}
        </button>
      </div>
      <div className="flex flex-wrap gap-1">
        {options.showLabels ? issue.labels.map((label) => <Badge key={label}>{label}</Badge>) : null}
        {options.showIssueType && issue.issueType ? <Badge>{issue.issueType}</Badge> : null}
        {options.showMilestone && issue.milestone ? <Badge>{issue.milestone}</Badge> : null}
        {options.showAssignees && issue.assignees.length > 0 ? (
          <span className="text-muted-foreground text-xs">{issue.assignees.join(', ')}</span>
        ) : null}
      </div>
      {actions.stepChoices.length > 0 ? (
        <NativeSelect
          label={`Status for #${issue.number}`}
          value={current}
          options={actions.stepChoices}
          onChange={(stepId) => actions.onStep(issue, stepId)}
        />
      ) : null}
    </article>
  );
}

function ColumnView({ column, issues, actions }: { column: Column; issues: readonly Issue[]; actions: BoardActions }) {
  return (
    <section aria-label={column.name} className="bg-surface-deep/40 flex w-64 shrink-0 flex-col gap-2 rounded-lg p-2">
      <h3 className="micro text-muted-foreground flex justify-between px-1 text-[11px]">
        <span>{column.name}</span>
        <span className="tabular-nums">{column.total}</span>
      </h3>
      {issues.length === 0 ? <p className="text-muted-foreground px-1 text-xs">No issues</p> : null}
      {issues.map((issue) => (
        <Card key={issue.id} issue={issue} actions={actions} />
      ))}
    </section>
  );
}

export function BoardColumns({
  columns,
  swimlane,
  lanes,
  actions,
}: {
  columns: readonly Column[];
  swimlane: Swimlane;
  lanes: LaneContext;
  actions: BoardActions;
}) {
  const visible = columns.filter((column) =>
    column.stepId
      ? !actions.options.hiddenStepIds.includes(column.stepId)
      : !actions.options.hiddenStatuses.includes(column.baseStatus),
  );
  const all = columns.flatMap((column) => column.issues);
  const laneList = groupLanes(all, swimlane, lanes);
  return (
    <div className="flex flex-col gap-4">
      {laneList.map((lane) => {
        const ids = new Set(lane.issues.map((issue) => issue.id));
        return (
          <div
            key={lane.key}
            role={swimlane.kind === 'none' ? undefined : 'group'}
            aria-label={lane.title || undefined}
          >
            {swimlane.kind === 'none' ? null : (
              <h2 className="mb-2 text-sm font-semibold">
                {lane.title} <span className="text-muted-foreground tabular-nums">({lane.issues.length})</span>
              </h2>
            )}
            <div className="flex gap-3 overflow-x-auto pb-1">
              {visible.map((column) => (
                <ColumnView
                  key={column.key}
                  column={column}
                  issues={column.issues.filter((issue) => ids.has(issue.id))}
                  actions={actions}
                />
              ))}
            </div>
          </div>
        );
      })}
    </div>
  );
}

export function IssueRows({ issues, actions }: { issues: readonly Issue[]; actions: BoardActions }) {
  if (issues.length === 0) return <p className="text-muted-foreground p-4 text-sm">No issues</p>;
  return (
    <ul className="border-border bg-card divide-border divide-y rounded-lg border">
      {issues.map((issue) => (
        <li key={issue.id} className={cn('flex items-center gap-3 px-3 py-2 text-[13px]')}>
          <input
            type="checkbox"
            aria-label={`Select #${issue.number}`}
            checked={actions.selected.has(issue.id)}
            onChange={() => actions.onToggle(issue)}
          />
          <button
            type="button"
            className="min-w-0 flex-1 text-left hover:underline"
            onClick={() => actions.onOpen(issue)}
          >
            <span className="text-muted-foreground tabular-nums">#{String(issue.number)}</span> {issue.title}
          </button>
          {actions.options.showLabels ? issue.labels.map((label) => <Badge key={label}>{label}</Badge>) : null}
          <Badge>{stepOf(issue, actions.steps)?.name ?? statusName(issue.status)}</Badge>
        </li>
      ))}
    </ul>
  );
}
