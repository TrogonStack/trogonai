import { Code, ConnectError } from '@connectrpc/connect';
import { board } from '@trogonai/proto';

import { newUlid } from '../ids';

export const baseStatusLabels: Record<number, string> = {
  [board.IssueStatus.BACKLOG]: 'Backlog',
  [board.IssueStatus.TODO]: 'Todo',
  [board.IssueStatus.IN_PROGRESS]: 'In progress',
  [board.IssueStatus.IN_REVIEW]: 'In review',
  [board.IssueStatus.DONE]: 'Done',
  [board.IssueStatus.NOT_PLANNED]: 'Not planned',
  [board.IssueStatus.DUPLICATE]: 'Duplicate',
};

export function baseStatusOptions() {
  return Object.entries(baseStatusLabels).map(([value, label]) => ({ value: Number(value), label }));
}

export const baseLabel = (status: board.IssueStatus) => baseStatusLabels[status] ?? 'Unknown';

export function activeSteps(steps: readonly board.BoardWorkflowStep[]) {
  return steps.filter((step) => !step.retired).sort((a, b) => a.position - b.position);
}

export function retiredSteps(steps: readonly board.BoardWorkflowStep[]) {
  return steps.filter((step) => step.retired).sort((a, b) => a.position - b.position);
}

export function newStepId(): string {
  return `wfs_${newUlid()}`;
}

// Mirrors Board's retire rule: a step that holds issues or rule references, is its base status's default,
// or is the last active step for that base status can only retire into a replacement.
export function replacementRequired(step: board.BoardWorkflowStep, candidates: number): boolean {
  return step.issueCount > 0n || step.ruleCount > 0n || step.defaultForBase || candidates === 0;
}

export function isRevisionConflict(error: unknown): boolean {
  return error instanceof ConnectError && error.code === Code.Aborted;
}

export function workflowErrorMessage(error: unknown): string {
  if (isRevisionConflict(error)) return 'The workflow changed. It was reloaded, try again.';
  if (error instanceof ConnectError) return error.rawMessage || error.message;
  return error instanceof Error ? error.message : 'Unexpected failure.';
}
