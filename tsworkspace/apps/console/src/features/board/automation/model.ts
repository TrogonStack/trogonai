import { board } from '@trogonai/proto';
import { z } from 'zod';

export const statusOptions = [
  { value: board.IssueStatus.BACKLOG, label: 'Backlog' },
  { value: board.IssueStatus.TODO, label: 'Todo' },
  { value: board.IssueStatus.IN_PROGRESS, label: 'In progress' },
  { value: board.IssueStatus.IN_REVIEW, label: 'In review' },
  { value: board.IssueStatus.DONE, label: 'Done' },
  { value: board.IssueStatus.NOT_PLANNED, label: 'Not planned' },
  { value: board.IssueStatus.DUPLICATE, label: 'Duplicate' },
] as const;

export function statusLabel(status: board.IssueStatus | undefined): string {
  return statusOptions.find((option) => option.value === status)?.label ?? 'Not set';
}

export const linkRoles = [
  { value: 'closing', label: 'Closing' },
  { value: 'informational', label: 'Informational' },
] as const;

export const defaultRuleId = 'github-default';

const wholeNumber = (message: string) => z.string().trim().regex(/^\d+$/, message);
const positive = (message: string) => wholeNumber(message).refine((value) => BigInt(value) > 0n, message);

const issueStatus = z.enum(board.IssueStatus).refine((value) => value !== board.IssueStatus.UNSPECIFIED);

export const ruleSchema = z.object({
  enabled: z.boolean(),
  integrationId: z.string().trim().min(1, 'Enter the GitHub integration ID'),
  repositoryId: positive('Enter a positive repository ID'),
  allowedBaseBranch: z.string().trim().min(1, 'Enter the allowed base branch'),
  requiredApprovals: wholeNumber('Enter a whole number from 0 to 32').refine(
    (value) => Number(value) <= 32,
    'Enter a whole number from 0 to 32',
  ),
  draftStatus: issueStatus,
  draftStep: z.string(),
  reviewStatus: issueStatus,
  reviewStep: z.string(),
  mergeStatus: issueStatus,
  mergeStep: z.string(),
});

export type RuleDraft = z.input<typeof ruleSchema>;

export function ruleDraft(rule: board.GitHubAutomationRule | undefined): RuleDraft {
  const target = (value: board.GitHubWorkflowTarget | undefined) => ({
    status: value?.baseStatus || board.IssueStatus.IN_PROGRESS,
    step: value?.stepId ?? '',
  });
  const draft = target(rule?.draftTarget);
  const review = target(rule?.reviewTarget);
  const merge = target(rule?.mergeTarget);
  return {
    enabled: rule?.enabled ?? false,
    integrationId: rule?.integrationId ?? '',
    repositoryId: rule ? String(rule.repositoryId) : '',
    allowedBaseBranch: rule?.allowedBaseBranch || 'main',
    requiredApprovals: String(rule?.requiredApprovals ?? 0),
    draftStatus: draft.status,
    draftStep: draft.step,
    reviewStatus: review.status,
    reviewStep: review.step,
    mergeStatus: merge.status,
    mergeStep: merge.step,
  };
}

export function ruleFromDraft(value: RuleDraft, current: board.GitHubAutomationRule | undefined) {
  const target = (baseStatus: board.IssueStatus, step: string) => ({
    baseStatus,
    stepId: step.trim() || undefined,
  });
  return {
    id: current?.id || defaultRuleId,
    enabled: value.enabled,
    integrationId: value.integrationId.trim(),
    repositoryId: BigInt(value.repositoryId.trim()),
    allowedBaseBranch: value.allowedBaseBranch.trim(),
    requiredApprovals: Number(value.requiredApprovals),
    draftTarget: target(value.draftStatus, value.draftStep),
    reviewTarget: target(value.reviewStatus, value.reviewStep),
    mergeTarget: target(value.mergeStatus, value.mergeStep),
  };
}

export const linkSchema = z.object({
  issueId: z.string().trim().min(1, 'Enter the issue ID'),
  repositoryId: positive('Enter a positive repository ID'),
  pullNumber: positive('Enter a positive pull request number'),
  role: z.enum(['closing', 'informational']),
  confirmed: z.boolean(),
});

export type LinkDraft = z.input<typeof linkSchema>;
