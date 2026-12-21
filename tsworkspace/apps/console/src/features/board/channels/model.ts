import type { board } from '@trogonai/proto';

import { newUlid } from '../ids';
import { reactionCatalog } from './reaction-catalog';

// Board accepts a schedule id only as `sch_` plus a lowercase ULID, and never mints one itself.
export function newScheduleId(): string {
  return `sch_${newUlid()}`;
}

export type ChannelView = 'threads' | 'activity' | 'tasks';

export const taskStateOptions = [
  { value: 'open', label: 'Open' },
  { value: 'waiting', label: 'Waiting' },
  { value: 'ready', label: 'Ready' },
  { value: 'claimed', label: 'Claimed' },
  { value: 'blocked', label: 'Blocked' },
  { value: 'completed', label: 'Completed' },
  { value: 'failed', label: 'Failed' },
  { value: 'canceled', label: 'Canceled' },
  { value: 'all', label: 'All' },
] as const;

export type TaskStateFilter = (typeof taskStateOptions)[number]['value'];

export const activityKinds = ['message.posted', 'message.edited', 'message.deleted'];
export const newChannelKinds = ['message.posted', 'task.created', 'channel.created'];
export const taskKinds = [
  'task.created',
  'task.attached',
  'task.ready',
  'task.claimed',
  'task.renewed',
  'task.released',
  'task.completed',
  'task.failed',
  'task.blocked',
  'task.unblocked',
  'task.canceled',
  'task.reopened',
  'task.assigned',
  'task.needs_changed',
  'task.expired',
  'task.session_recorded',
  'task.permission_requested',
  'task.permission_answered',
  'task.permission_cleared',
  'task.live_run_recorded',
  'task.live_run_cleared',
];
export const workspaceKinds = [
  ...new Set([
    ...activityKinds,
    ...newChannelKinds,
    'labels.changed',
    'reaction.added',
    'reaction.removed',
    ...taskKinds,
  ]),
];

// One filter per line. A bare key matches any value, `key=a|b` matches either value.
export function labelLines(text: string): string[] {
  return text
    .split('\n')
    .map((line) => line.trim())
    .filter(Boolean);
}

export function labelMap(text: string): Record<string, string> {
  const labels: Record<string, string> = {};
  for (const line of labelLines(text)) {
    const at = line.indexOf('=');
    if (at < 1 || at === line.length - 1) throw new Error('Enter labels as key=value, one per line.');
    const key = line.slice(0, at).trim();
    if (Object.hasOwn(labels, key)) throw new Error('A label key can only appear once.');
    labels[key] = line.slice(at + 1).trim();
  }
  return labels;
}

export function taskIds(value: string): string[] {
  const ids = new Set<string>();
  for (const token of value.split(/[\s,]+/)) {
    if (!token) continue;
    const id = /^#?(?:tsk_)?([0-7][0-9a-hjkmnp-tv-z]{25})$/.exec(token)?.[1];
    if (!id) throw new Error('Enter a valid task ID for each dependency.');
    ids.add(`tsk_${id}`);
  }
  return [...ids];
}

export function firstLine(message: board.Message | undefined): string {
  return message?.content?.markdown.trim().split('\n')[0] || 'Message';
}

export function formatTime(ms: bigint | number): string {
  return new Date(Number(ms)).toLocaleString();
}

export function sandboxTerminalRef(value: string): { leaseId: string; terminalId: string } | undefined {
  const match = /^sandbox-terminal:([A-Za-z0-9_-]{1,128}):([A-Za-z0-9_-]{1,64})$/.exec(value);
  return match ? { leaseId: match[1]!, terminalId: match[2]! } : undefined;
}

export const permissionScopes: Record<string, string> = {
  allow_once: 'Allow once',
  allow_always: 'Allow always',
  reject_once: 'Reject once',
  reject_always: 'Reject always',
};

export function permissionChoiceLabel(option: board.TaskPermissionOption): string {
  const scope = permissionScopes[option.kind] ?? 'Unknown scope';
  const label = option.label || option.optionId;
  return label === scope ? scope : `${scope} · ${label}`;
}

export function isRejection(option: board.TaskPermissionOption): boolean {
  return option.kind === 'reject_once' || option.kind === 'reject_always';
}

export function hasLiveLease(task: board.Task | undefined, now = Date.now()): boolean {
  return task?.state === 'claimed' && Number(task.lease?.expiresAtMs ?? 0) > now;
}

// A run reference becomes a link only when it is an HTTPS URL without credentials; anything else stays text.
export function runReference(value: string): { href: string } | undefined {
  let url: URL;
  try {
    url = new URL(value);
  } catch {
    return undefined;
  }
  return url.protocol === 'https:' && !url.username && !url.password ? { href: url.href } : undefined;
}

export function pendingPermission(task: board.Task | undefined, now = Date.now()): board.TaskPermission | undefined {
  const permission = task?.permission;
  if (
    !task ||
    !permission?.requestId ||
    !(Number(permission.expiresAtMs) > now) ||
    permission.responseOptionId ||
    permission.responseCancelled ||
    !hasLiveLease(task, now) ||
    permission.epoch !== task.lease?.epoch ||
    permission.session !== task.session
  ) {
    return undefined;
  }
  return permission;
}

export type TaskStatusKind = 'complete' | 'fail' | 'block' | 'unblock' | 'reopen' | 'cancel';

export const taskStatusActions: Record<
  TaskStatusKind,
  { button: string; reason?: string; confirm?: string; saved: string }
> = {
  complete: { button: 'Complete task', saved: 'Task completed.' },
  fail: { button: 'Fail task', reason: 'Failure reason', confirm: 'Confirm failure', saved: 'Task failed.' },
  block: { button: 'Block task', reason: 'Blocking reason', confirm: 'Confirm block', saved: 'Task blocked.' },
  unblock: { button: 'Unblock task', saved: 'Task unblocked.' },
  reopen: { button: 'Reopen task', saved: 'Task reopened.' },
  cancel: { button: 'Cancel task', confirm: 'Confirm cancellation', saved: 'Task canceled.' },
};

// `heldHere` is whether this tab holds the task's lease; see `leaseHeldHere`.
export function taskStatusAllowed(kind: TaskStatusKind, thread: board.Thread, heldHere: boolean): boolean {
  const task = thread.task;
  const access = thread.taskAccess;
  if (!task || !access) return false;
  switch (kind) {
    case 'complete':
      return access.canComplete && heldHere;
    case 'fail':
      return access.canManageLease && heldHere;
    case 'block':
      return access.canBlock && (task.state !== 'claimed' || heldHere);
    case 'unblock':
      return access.canUnblock;
    case 'reopen':
      return access.canReopen;
    case 'cancel':
      return access.canCancel;
  }
}

// Unread tracking is per viewer and kept in the browser; a broken store only loses the dots.
const positionPattern = /^\d{1,20}$/;

export function unreadKey(boardId: string, viewer: string): string {
  return `board.inspector.seen:${JSON.stringify([boardId, viewer])}`;
}

// The read positions another visit saved, or undefined when there are none yet.
export function readPositions(key: string): Record<string, string> | undefined {
  try {
    const saved = localStorage.getItem(key);
    if (saved === null) return undefined;
    const parsed: unknown = JSON.parse(saved);
    if (!parsed || typeof parsed !== 'object') return undefined;
    return Object.fromEntries(
      Object.entries(parsed).filter(
        (entry): entry is [string, string] => typeof entry[1] === 'string' && positionPattern.test(entry[1]),
      ),
    );
  } catch {
    return undefined;
  }
}

// Keeps whichever position is newer for each channel, so tabs never move each other's reads back.
export function mergePositions(
  positions: Record<string, string>,
  other: Record<string, string> | undefined,
): Record<string, string> {
  const merged = { ...positions };
  for (const [channel, position] of Object.entries(other ?? {})) {
    if (isNewer(position, merged[channel])) merged[channel] = position;
  }
  return merged;
}

// Saves the positions merged with any newer ones another tab stored, and returns what was saved.
export function savePositions(key: string, positions: Record<string, string>): Record<string, string> {
  const merged = mergePositions(positions, readPositions(key));
  try {
    localStorage.setItem(key, JSON.stringify(merged));
  } catch {
    // Unread dots are a convenience.
  }
  return merged;
}

export function isNewer(position: bigint | string | undefined, seen: string | undefined): boolean {
  return BigInt(position ?? 0) > BigInt(seen ?? 0);
}

const reactionChoices = new Map(reactionCatalog);

export const reactionIds: readonly string[] = reactionCatalog.map(([id]) => id);

// The accessible name the old Board page gave a reaction.
export function reactionName(id: string): string {
  return id === 'party' ? 'Celebrate' : id.replaceAll('_', ' ').replace(/^./, (letter) => letter.toUpperCase());
}

// The catalog glyph, with the emoji presentation selector added where a bare glyph would render as text.
export function reactionGlyph(id: string): string {
  const glyph = reactionChoices.get(id) ?? id;
  return /^\p{Emoji}$/u.test(glyph) && !/^\p{Emoji_Presentation}$/u.test(glyph) ? `${glyph}\u{FE0F}` : glyph;
}
