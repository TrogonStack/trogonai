import type { board } from '@trogonai/proto';
import { useState } from 'react';

import { TableEmptyState } from '@/components/data-table';
import { FaultAlert } from '@/components/fault-alert';
import { SelectField } from '@/components/field';
import { PageHeader } from '@/components/page-header';
import { Card, CardContent } from '@/components/ui/card';
import { Skeleton } from '@/components/ui/skeleton';

import { useTriageIssues, useTriageQuery, triageViews, type TriageView } from './queries';
import { TriageControls } from './triage-controls';

function details(entry: board.IssueTriageEntry): string {
  return [
    `State: ${entry.state}`,
    `Reviewer: ${entry.reviewer || 'Unassigned'}`,
    entry.ruleId ? `Rule: ${entry.ruleId}` : '',
    entry.snoozedUntilMs ? `Returns: ${new Date(Number(entry.snoozedUntilMs)).toLocaleString()}` : '',
    entry.decision?.outcome ? `Decision: ${entry.decision.outcome}` : '',
    entry.decision?.reason ? `Reason: ${entry.decision.reason}` : '',
  ]
    .filter(Boolean)
    .join(' · ');
}

function EntryList({
  boardId,
  entries,
  onOpenIssue,
}: {
  boardId: string;
  entries: readonly board.IssueTriageEntry[];
  onOpenIssue?: (issueId: string) => void;
}) {
  const issues = useTriageIssues(boardId, entries);
  if (entries.length === 0) {
    return (
      <Card>
        <CardContent>
          <TableEmptyState
            title="No triage entries in this queue."
            message="Submissions that need review appear here."
          />
        </CardContent>
      </Card>
    );
  }
  return (
    <div className="flex flex-col gap-3">
      {entries.map((entry) => {
        const issue = issues.get(entry.id);
        return (
          <Card key={entry.id} role="article" aria-label={`Triage entry ${entry.id}`}>
            <CardContent className="flex flex-col gap-3 py-4">
              <h2 className="text-[13px] font-semibold">
                {onOpenIssue ? (
                  <button
                    type="button"
                    className="text-left hover:underline"
                    onClick={() => onOpenIssue(entry.issueId)}
                  >
                    {issue ? `#${issue.number} ${issue.title}` : entry.issueId}
                  </button>
                ) : issue ? (
                  `#${issue.number} ${issue.title}`
                ) : (
                  entry.issueId
                )}
              </h2>
              <p className="text-muted-foreground text-xs">{details(entry)}</p>
              <TriageControls boardId={boardId} entry={entry} />
            </CardContent>
          </Card>
        );
      })}
    </div>
  );
}

export function TriageScreen({ boardId, onOpenIssue }: { boardId: string; onOpenIssue?: (issueId: string) => void }) {
  const [view, setView] = useState<TriageView>('active');
  const query = useTriageQuery(boardId, view);
  return (
    <div className="flex flex-col gap-6">
      <PageHeader eyebrow="Board" title="Triage" />
      <SelectField
        id="triage-queue"
        label="Queue"
        className="w-52"
        value={view}
        options={triageViews}
        onChange={setView}
      />
      {query.error ? (
        <FaultAlert error={query.error} title="Could not load the triage queue" />
      ) : query.isPending ? (
        <div role="status" aria-busy="true" className="flex flex-col gap-2">
          <span className="sr-only">Loading the triage queue</span>
          <Skeleton className="h-24 w-full" />
          <Skeleton className="h-24 w-full" />
        </div>
      ) : (
        <EntryList boardId={boardId} entries={query.data} onOpenIssue={onOpenIssue} />
      )}
    </div>
  );
}
