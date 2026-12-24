import { board } from '@trogonai/proto';
import { useState } from 'react';

import { NativeSelect } from '@/components/field';
import { Badge } from '@/components/ui/badge';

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

function Details({ issue, options }: { issue: Issue; options: ViewOptions }) {
  const labels = options.showLabels ? issue.labels : [];
  const type = options.showIssueType ? issue.issueType : undefined;
  const milestone = options.showMilestone ? issue.milestone : undefined;
  const assignees = options.showAssignees ? issue.assignees : [];
  if (labels.length === 0 && !type && !milestone && assignees.length === 0) return null;
  return (
    <div className="flex flex-wrap items-center gap-1">
      {labels.map((label) => (
        <Badge key={label}>{label}</Badge>
      ))}
      {type ? <Badge title="Issue type">{type}</Badge> : null}
      {milestone ? <Badge title="Milestone">{milestone}</Badge> : null}
      {assignees.length > 0 ? (
        <span title="Assignees" className="text-muted-foreground text-xs">
          {assignees.join(', ')}
        </span>
      ) : null}
    </div>
  );
}

function StatusSelect({ issue, actions, className }: { issue: Issue; actions: BoardActions; className?: string }) {
  if (actions.stepChoices.length === 0) return null;
  return (
    <NativeSelect
      className={className}
      label={`Status for #${issue.number}`}
      value={stepOf(issue, actions.steps)?.id ?? ''}
      options={actions.stepChoices}
      onChange={(stepId) => actions.onStep(issue, stepId)}
    />
  );
}

function Selector({ issue, actions, className }: { issue: Issue; actions: BoardActions; className?: string }) {
  return (
    <input
      type="checkbox"
      aria-label={`Select #${issue.number}`}
      checked={actions.selected.has(issue.id)}
      onChange={() => actions.onToggle(issue)}
      className={className}
    />
  );
}

function Title({ issue, actions }: { issue: Issue; actions: BoardActions }) {
  return (
    <button type="button" className="min-w-0 flex-1 text-left hover:underline" onClick={() => actions.onOpen(issue)}>
      <span className="text-muted-foreground tabular-nums">#{String(issue.number)}</span> {issue.title}
    </button>
  );
}

function Card({ issue, actions, onDrag }: { issue: Issue; actions: BoardActions; onDrag: (issue?: Issue) => void }) {
  return (
    <article
      aria-label={`Issue #${issue.number}`}
      draggable
      onDragStart={(event) => {
        event.dataTransfer?.setData('text/plain', issue.id);
        onDrag(issue);
      }}
      onDragEnd={() => onDrag(undefined)}
      className="border-border bg-card flex cursor-grab flex-col gap-1.5 rounded-md border p-2.5 text-[13px]"
    >
      <div className="flex items-start gap-2">
        <Selector issue={issue} actions={actions} className="mt-1" />
        <Title issue={issue} actions={actions} />
      </div>
      <Details issue={issue} options={actions.options} />
      <StatusSelect issue={issue} actions={actions} />
    </article>
  );
}

interface DropTarget {
  readonly accepts: () => boolean;
  readonly onDrop: () => void;
}

function ColumnView({
  column,
  issues,
  count,
  actions,
  onDrag,
  target,
}: {
  column: Column;
  issues: readonly Issue[];
  count: number;
  actions: BoardActions;
  onDrag: (issue?: Issue) => void;
  target: DropTarget;
}) {
  const [over, setOver] = useState(false);
  return (
    <section
      aria-label={column.name}
      data-over={over || undefined}
      onDragOver={(event) => {
        if (!target.accepts()) return;
        event.preventDefault();
        setOver(true);
      }}
      onDragLeave={() => setOver(false)}
      onDrop={(event) => {
        event.preventDefault();
        setOver(false);
        if (target.accepts()) target.onDrop();
      }}
      className="bg-surface-deep/40 data-[over=true]:ring-ring/60 flex w-64 shrink-0 flex-col gap-2 rounded-lg p-2 data-[over=true]:ring-2"
    >
      <h3 className="micro text-muted-foreground flex justify-between px-1 text-[11px]">
        <span>{column.name}</span>
        <span className="tabular-nums">{count}</span>
      </h3>
      {issues.length === 0 ? <p className="text-muted-foreground px-1 text-xs">No issues</p> : null}
      {issues.map((issue) => (
        <Card key={issue.id} issue={issue} actions={actions} onDrag={onDrag} />
      ))}
    </section>
  );
}

/** Columns the view shows: hidden workflow steps, or hidden base statuses on servers without steps, are left out. */
export function visibleColumns(columns: readonly Column[], options: ViewOptions): Column[] {
  return columns.filter((column) =>
    column.stepId
      ? !options.hiddenStepIds.includes(column.stepId)
      : !options.hiddenStatuses.includes(column.baseStatus),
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
  const [dragged, setDragged] = useState<Issue>();
  const visible = visibleColumns(columns, actions.options);
  const all = visible.flatMap((column) => column.issues);
  const laneList = groupLanes(all, swimlane, lanes);
  const grouped = swimlane.kind !== 'none';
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
              {visible.map((column) => {
                const issues = column.issues.filter((issue) => ids.has(issue.id));
                const stepId = column.stepId;
                return (
                  <ColumnView
                    key={column.key}
                    column={column}
                    issues={issues}
                    count={grouped ? issues.length : column.total}
                    actions={actions}
                    onDrag={setDragged}
                    target={{
                      // A card only lands in a column of its own swimlane, and only on a workflow step.
                      accepts: () => Boolean(dragged && stepId && ids.has(dragged.id)),
                      onDrop: () => {
                        if (!dragged || !stepId) return;
                        if (stepOf(dragged, actions.steps)?.id !== stepId) actions.onStep(dragged, stepId);
                        setDragged(undefined);
                      },
                    }}
                  />
                );
              })}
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
        <li key={issue.id} className="flex flex-wrap items-center gap-3 px-3 py-2 text-[13px]">
          <Selector issue={issue} actions={actions} />
          <Title issue={issue} actions={actions} />
          <Details issue={issue} options={actions.options} />
          {actions.stepChoices.length > 0 ? (
            <StatusSelect issue={issue} actions={actions} className="w-40" />
          ) : (
            <Badge>{stepOf(issue, actions.steps)?.name ?? statusName(issue.status)}</Badge>
          )}
        </li>
      ))}
    </ul>
  );
}
