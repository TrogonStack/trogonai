import { Code, ConnectError } from '@connectrpc/connect';
import type { board } from '@trogonai/proto';

import { newUlid } from '../ids';

export const healthLabels = { on_track: 'On track', at_risk: 'At risk', off_track: 'Off track' } as const;
export const lifecycleLabels = { active: 'Active', completed: 'Completed', archived: 'Archived' } as const;

export type Health = keyof typeof healthLabels;
export type Lifecycle = keyof typeof lifecycleLabels;

export function healthOptions() {
  return (Object.keys(healthLabels) as Health[]).map((value) => ({ value, label: healthLabels[value] }));
}

export function lifecycleOptions() {
  return (Object.keys(lifecycleLabels) as Lifecycle[]).map((value) => ({ value, label: lifecycleLabels[value] }));
}

export function newIdentifier(): string {
  return Array.from(crypto.getRandomValues(new Uint8Array(13)), (byte) => byte.toString(16).padStart(2, '0')).join('');
}

export function newProjectId(): string {
  return `bpr_${newUlid()}`;
}

// The operator's calendar date, not the UTC one, so an evening update is dated the day it was written.
export function today(now = new Date()): string {
  const pad = (value: number) => String(value).padStart(2, '0');
  return `${now.getFullYear()}-${pad(now.getMonth() + 1)}-${pad(now.getDate())}`;
}

export function healthText(update: board.ProjectHealthUpdate): string {
  const label = healthLabels[update.health as Health] ?? update.health;
  return [label, update.occurredOn, update.author, update.explanation].join(' · ');
}

export function progressText(progress: board.ProjectProgress | undefined): string | undefined {
  if (!progress || progress.percentCompleted === undefined) return undefined;
  return `${progress.completedMembers} of ${progress.eligibleMembers} eligible issues complete (${progress.percentCompleted}%)`;
}

export interface TimelineItem {
  date: string;
  title: string;
  milestone?: board.ProjectMilestone;
}

export function timelineItems(project: board.BoardProject): TimelineItem[] {
  const items: TimelineItem[] = [];
  if (project.startDate) items.push({ date: project.startDate, title: 'Start' });
  if (project.targetDate) items.push({ date: project.targetDate, title: 'Target' });
  for (const milestone of project.milestones) items.push({ date: milestone.date, title: milestone.name, milestone });
  for (const member of project.members) {
    if (member.plannedStartDate) items.push({ date: member.plannedStartDate, title: `Start · ${member.title}` });
    if (member.plannedTargetDate) items.push({ date: member.plannedTargetDate, title: `Target · ${member.title}` });
  }
  return items.sort((a, b) => a.date.localeCompare(b.date));
}

export function projectErrorMessage(error: unknown): string {
  if (error instanceof ConnectError) {
    if (error.code === Code.Aborted) return 'This project changed. Refresh and try again.';
    return error.rawMessage || error.message;
  }
  return error instanceof Error ? error.message : 'Unexpected failure.';
}

export const statusLabels: Record<number, string> = {
  1: 'Backlog',
  2: 'Todo',
  3: 'In progress',
  4: 'In review',
  5: 'Done',
  6: 'Not planned',
  7: 'Duplicate',
};

// Step ids repeat across boards, so only a member of the board whose steps are loaded takes a step name; a
// member from another board shows its base status.
export function memberStatus(
  member: board.ProjectMember,
  boardId: string,
  steps: readonly board.BoardWorkflowStep[],
): string {
  const step =
    member.workflowStepId && member.boardId === boardId
      ? steps.find((item) => item.id === member.workflowStepId)
      : undefined;
  return step?.name ?? statusLabels[member.status] ?? 'Unknown';
}
