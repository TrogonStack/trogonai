import { create } from '@bufbuild/protobuf';
import { useMutation, useQueryClient } from '@tanstack/react-query';
import { board } from '@trogonai/proto';

import { useBoardClient } from '../context';
import { names, newId } from './model';
import { issueKeys } from './queries';

type Issue = board.Issue;

export function useInvalidateIssues(boardId: string) {
  const queryClient = useQueryClient();
  return () => queryClient.invalidateQueries({ queryKey: issueKeys.all(boardId) });
}

export interface StepChange {
  readonly issue: Issue;
  readonly stepId: string;
  /** Present when the target step is a Duplicate step, which needs the canonical issue. */
  readonly duplicateOfIssueId?: string;
}

export function useUpdateIssue(boardId: string) {
  const client = useBoardClient();
  const invalidate = useInvalidateIssues(boardId);
  return useMutation({
    mutationFn: ({
      issue,
      patch,
    }: {
      issue: Issue;
      patch: Parameters<typeof create<typeof board.IssuePatchSchema>>[1];
    }) =>
      client.updateIssue({
        boardId,
        issueId: issue.id,
        ifRevision: issue.revision,
        patch: create(board.IssuePatchSchema, patch),
      }),
    onSettled: invalidate,
  });
}

/** A step change is an update, except a Duplicate step, which closes the issue as a duplicate of another. */
export function useChangeStep(boardId: string) {
  const client = useBoardClient();
  const invalidate = useInvalidateIssues(boardId);
  return useMutation({
    mutationFn: ({ issue, stepId, duplicateOfIssueId }: StepChange) =>
      duplicateOfIssueId
        ? client.closeIssue({
            boardId,
            issueId: issue.id,
            reason: board.IssueCloseReason.DUPLICATE,
            duplicateOfIssueId,
            ifRevision: issue.revision,
            workflowStepId: stepId,
          })
        : client.updateIssue({
            boardId,
            issueId: issue.id,
            ifRevision: issue.revision,
            patch: create(board.IssuePatchSchema, { workflowStepId: stepId }),
          }),
    onSettled: invalidate,
  });
}

export type BulkAction =
  | { kind: 'status'; stepId: string }
  | { kind: 'addLabel' | 'removeLabel'; value: string }
  | { kind: 'addAssignee' | 'removeAssignee'; value: string }
  | { kind: 'milestone'; value: string }
  | { kind: 'clearMilestone' }
  | { kind: 'sharedFields'; typeChange: 'keep' | 'clear' | string; fields: Record<string, board.IssueField | null> };

export interface BulkFailure {
  readonly number: bigint;
  readonly message: string;
}

export interface BulkResult {
  readonly updated: number;
  readonly total: number;
  readonly failures: readonly BulkFailure[];
}

export function bulkPatch(
  issue: Issue,
  action: BulkAction,
): Parameters<typeof create<typeof board.IssuePatchSchema>>[1] | undefined {
  switch (action.kind) {
    case 'status':
      return { workflowStepId: action.stepId };
    case 'addLabel':
      return { labels: names([...new Set([...issue.labels, action.value])]) };
    case 'removeLabel':
      return { labels: names(issue.labels.filter((label) => label !== action.value)) };
    case 'removeAssignee':
      return { assignees: names(issue.assignees.filter((who) => who !== action.value)) };
    case 'milestone':
      return { milestoneChange: { case: 'milestone', value: action.value } };
    case 'clearMilestone':
      return { milestoneChange: { case: 'clearMilestone', value: {} } };
    case 'sharedFields': {
      const set: Record<string, board.IssueField> = {};
      const clear: string[] = [];
      for (const [id, value] of Object.entries(action.fields)) {
        if (value) set[id] = value;
        else clear.push(id);
      }
      return {
        ...(action.typeChange === 'clear'
          ? { tenantTypeChange: { case: 'clearTenantType' as const, value: {} } }
          : action.typeChange !== 'keep'
            ? { tenantTypeChange: { case: 'tenantTypeId' as const, value: action.typeChange } }
            : {}),
        tenantFields: set,
        clearTenantFields: clear,
      };
    }
    default:
      return undefined;
  }
}

/** Applies one action to each issue in turn with that issue's own revision, collecting per-issue failures. */
export function useBulkApply(boardId: string) {
  const client = useBoardClient();
  const invalidate = useInvalidateIssues(boardId);
  return useMutation({
    mutationFn: async ({ issues, action }: { issues: readonly Issue[]; action: BulkAction }): Promise<BulkResult> => {
      const failures: BulkFailure[] = [];
      let updated = 0;
      for (const issue of issues) {
        try {
          if (action.kind === 'addAssignee') {
            await client.assignIssue({
              boardId,
              issueId: issue.id,
              principalId: action.value,
              ifRevision: issue.revision,
              idempotencyKey: newId('bulk-assign'),
            });
          } else {
            const patch = bulkPatch(issue, action);
            await client.updateIssue({
              boardId,
              issueId: issue.id,
              ifRevision: issue.revision,
              patch: create(board.IssuePatchSchema, patch ?? {}),
            });
          }
          updated += 1;
        } catch (error) {
          failures.push({ number: issue.number, message: error instanceof Error ? error.message : 'Update failed.' });
        }
      }
      return { updated, total: issues.length, failures };
    },
    onSettled: invalidate,
  });
}

export function bulkSummary(result: BulkResult): string {
  return `${result.updated} of ${result.total} issues updated.`;
}
