import { useForm } from '@tanstack/react-form';
import type { board } from '@trogonai/proto';
import { useState } from 'react';
import { z } from 'zod';

import { FaultAlert } from '@/components/fault-alert';
import { FieldShell, firstMessage } from '@/components/field';
import { PageHeader } from '@/components/page-header';
import { Button } from '@/components/ui/button';
import { Card } from '@/components/ui/card';
import { Input } from '@/components/ui/input';
import { Skeleton } from '@/components/ui/skeleton';
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from '@/components/ui/table';
import { cn } from '@/lib/utils';

import {
  exclusionLabels,
  exclusionReasons,
  formatDuration,
  formatTime,
  utcDayRange,
  type ExclusionReason,
} from './format';
import { useInsightsQuery, type InsightsRange } from './queries';

const day = z.string().regex(/^\d{4}-\d{2}-\d{2}$/, 'Enter a date.');
const rangeSchema = z.object({ start: day, end: day });

type Group = 'all' | 'eligible' | 'excluded' | ExclusionReason;

const groupCaptions: Record<'all' | 'eligible' | 'excluded', string> = {
  all: 'Completed issues',
  eligible: 'Issues in the median',
  excluded: 'Excluded issues',
};

const captionOf = (group: Group) =>
  group in groupCaptions ? groupCaptions[group as 'all'] : exclusionLabels[group as ExclusionReason];

function Metric({
  id,
  label,
  value,
  group,
  active,
  onSelect,
}: {
  id: string;
  label: string;
  value: string;
  group: Group;
  active: boolean;
  onSelect: (group: Group) => void;
}) {
  return (
    <button
      type="button"
      aria-pressed={active}
      className={cn(
        'border-border bg-card hover:bg-muted/40 flex min-w-0 flex-col gap-1 rounded-lg border p-4 text-left',
        active && 'border-primary-ink',
      )}
      onClick={() => onSelect(group)}
    >
      <span className="micro text-muted-foreground text-[10px]">{label}</span>
      <strong id={id} className="font-mono text-2xl font-semibold tabular-nums">
        {value}
      </strong>
    </button>
  );
}

function IssueRows({
  rows,
  onOpenIssue,
}: {
  rows: readonly board.InsightIssue[];
  onOpenIssue: (issueId: string) => void;
}) {
  return (
    <Table aria-label="Issues">
      <TableHeader>
        <TableRow>
          <TableHead>Issue</TableHead>
          <TableHead>Completed</TableHead>
          <TableHead>Started</TableHead>
          <TableHead>Cycle time</TableHead>
        </TableRow>
      </TableHeader>
      <TableBody>
        {rows.length === 0 ? (
          <TableRow>
            <TableCell colSpan={4} className="text-muted-foreground">
              No matching issues in this range.
            </TableCell>
          </TableRow>
        ) : (
          rows.map((issue) => (
            <TableRow key={`${issue.id}-${issue.completedAtMs}`}>
              <TableCell>
                <button
                  type="button"
                  className="text-left text-[13px] font-medium hover:underline"
                  aria-label={`Open issue #${issue.number}: ${issue.title}`}
                  onClick={() => onOpenIssue(issue.id)}
                >
                  #{String(issue.number)} {issue.title}
                </button>
              </TableCell>
              <TableCell>{formatTime(Number(issue.completedAtMs))}</TableCell>
              <TableCell>
                {issue.startedAtMs === undefined ? 'Unknown' : formatTime(Number(issue.startedAtMs))}
              </TableCell>
              <TableCell>
                {issue.cycleTimeMs === undefined
                  ? (exclusionLabels[issue.exclusionReason as ExclusionReason] ?? 'Unknown')
                  : formatDuration(Number(issue.cycleTimeMs))}
              </TableCell>
            </TableRow>
          ))
        )}
      </TableBody>
    </Table>
  );
}

function Report({ result, onOpenIssue }: { result: board.BoardInsights; onOpenIssue: (issueId: string) => void }) {
  const [group, setGroup] = useState<Group>('all');
  const all = result.issues;
  const eligible = all.filter((issue) => issue.cycleTimeMs !== undefined);
  const excluded = all.filter((issue) => issue.exclusionReason !== '').concat(result.excludedCompletions);
  const rows =
    group === 'all'
      ? all
      : group === 'eligible'
        ? eligible
        : group === 'excluded'
          ? excluded
          : excluded.filter((issue) => issue.exclusionReason === group);
  return (
    <div className="flex flex-col gap-4">
      <div role="group" aria-label="Report summary" className="grid grid-cols-2 gap-3 xl:grid-cols-4">
        <Metric
          id="insights-throughput"
          label="Throughput"
          value={String(result.throughput)}
          group="all"
          active={group === 'all'}
          onSelect={setGroup}
        />
        <Metric
          id="insights-median"
          label="Median cycle time"
          value={
            result.medianCycleTimeMs === undefined ? 'No median' : formatDuration(Number(result.medianCycleTimeMs))
          }
          group="eligible"
          active={group === 'eligible'}
          onSelect={setGroup}
        />
        <Metric
          id="insights-sample"
          label="Eligible sample"
          value={String(result.eligibleSampleSize)}
          group="eligible"
          active={group === 'eligible'}
          onSelect={setGroup}
        />
        <Metric
          id="insights-excluded"
          label="Excluded from median"
          value={String(result.excludedCount)}
          group="excluded"
          active={group === 'excluded'}
          onSelect={setGroup}
        />
      </div>
      <div className="flex flex-wrap gap-2">
        {exclusionReasons.map((reason) => {
          const count = excluded.filter((issue) => issue.exclusionReason === reason).length;
          return count === 0 ? null : (
            <Button key={reason} type="button" size="sm" variant="outline" onClick={() => setGroup(reason)}>
              {exclusionLabels[reason]} ({count})
            </Button>
          );
        })}
      </div>
      <p role="status" className="text-muted-foreground text-xs">
        {result.complete ? 'Complete history.' : 'Catching up: this report is incomplete.'}
      </p>
      <p className="text-muted-foreground text-xs">
        {result.lastProcessedEventAtMs === undefined
          ? 'No processed events for visible issues.'
          : `Last processed event: ${formatTime(Number(result.lastProcessedEventAtMs))}`}
      </p>
      <Card>
        <h2 className="micro border-border border-b px-4 py-3">{captionOf(group)}</h2>
        <IssueRows rows={rows} onOpenIssue={onOpenIssue} />
      </Card>
    </div>
  );
}

export function InsightsScreen({ boardId, onOpenIssue }: { boardId: string; onOpenIssue: (issueId: string) => void }) {
  const defaults = utcDayRange();
  const [range, setRange] = useState<InsightsRange>({ startDate: defaults.start, endDate: defaults.end });
  const query = useInsightsQuery(boardId, range);
  const form = useForm({
    defaultValues: { start: defaults.start, end: defaults.end },
    validators: { onSubmit: rangeSchema },
    onSubmit: async ({ value }) => {
      if (value.start === range.startDate && value.end === range.endDate) await query.refetch();
      else setRange({ startDate: value.start, endDate: value.end });
    },
  });
  return (
    <div className="flex flex-col gap-6">
      <PageHeader eyebrow="Board" title="Insights" />
      <form
        aria-label="Insights range"
        noValidate
        className="flex flex-wrap items-end gap-3"
        onSubmit={(event) => {
          event.preventDefault();
          void form.handleSubmit();
        }}
      >
        <form.Field name="start">
          {(field) => (
            <FieldShell id="insights-start" label="From (UTC, inclusive)" error={firstMessage(field.state.meta.errors)}>
              <Input
                id="insights-start"
                type="date"
                value={field.state.value}
                onChange={(event) => field.handleChange(event.target.value)}
                onBlur={field.handleBlur}
              />
            </FieldShell>
          )}
        </form.Field>
        <form.Field name="end">
          {(field) => (
            <FieldShell id="insights-end" label="To (UTC, exclusive)" error={firstMessage(field.state.meta.errors)}>
              <Input
                id="insights-end"
                type="date"
                value={field.state.value}
                onChange={(event) => field.handleChange(event.target.value)}
                onBlur={field.handleBlur}
              />
            </FieldShell>
          )}
        </form.Field>
        <Button type="submit" disabled={query.isFetching}>
          Run report
        </Button>
      </form>
      {query.isError ? (
        <FaultAlert error={query.error} title="Could not load the report" />
      ) : query.isFetching || !query.data ? (
        <div role="status" aria-busy="true" className="flex flex-col gap-2">
          <span className="sr-only">Loading report...</span>
          <Skeleton className="h-20 w-full" />
        </div>
      ) : (
        <Report key={`${range.startDate}:${range.endDate}`} result={query.data} onOpenIssue={onOpenIssue} />
      )}
    </div>
  );
}
