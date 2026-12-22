import type { MessageInitShape } from '@bufbuild/protobuf';
import { Code, ConnectError } from '@connectrpc/connect';
import type { board } from '@trogonai/proto';

import type { TaskStatusKind } from './model';

// State the old Board page kept in memory for one browser tab: write keys for unacknowledged writes,
// the task leases this tab claimed, and the task drafts that survive thread switches. A reload or a
// second tab starts empty, so a lease claimed elsewhere never counts as held here.

export type TaskAction = NonNullable<MessageInitShape<typeof board.ChangeTaskRequestSchema>['action']>;
export type LeaseKind = 'claim' | 'renew' | 'release';

export interface LeaseRecord {
  lease?: board.Lease;
  observed?: boolean;
  pending?: { kind: LeaseKind; action: TaskAction };
  busy?: boolean;
  validationRequired?: boolean;
}

export interface StatusDraft {
  kind: TaskStatusKind;
  epoch: bigint | undefined;
  reason: string;
  action?: TaskAction;
  busy?: boolean;
}

export type EditKind = 'assignment' | 'needs';

export interface EditDraft {
  open: boolean;
  value: string;
  original?: string;
  busy?: boolean;
}

let pendingWrites = new WeakMap<object, { signature: string; key: string }>();
let leaseRecords = new Map<string, LeaseRecord>();
let statusDrafts = new Map<string, StatusDraft>();
let editDrafts = new Map<string, EditDraft>();
let permissionOwners = new Map<string, object>();

const permissionOwnerLimit = 256;

// Serializes a write for comparison; bigint fields are written as strings.
export function signature(value: unknown): string {
  return JSON.stringify(value, (_key, item: unknown) => (typeof item === 'bigint' ? item.toString() : item));
}

// The write key for `owner`: the same while the write is unchanged, new when it changes.
export function writeKey(owner: object, request: unknown): string {
  const next = signature(request);
  let pending = pendingWrites.get(owner);
  if (pending?.signature !== next) {
    pending = { signature: next, key: crypto.randomUUID() };
    pendingWrites.set(owner, pending);
  }
  return pending.key;
}

export function dropWriteKey(owner: object): void {
  pendingWrites.delete(owner);
}

export function hasWriteKey(owner: object): boolean {
  return pendingWrites.has(owner);
}

// Board refused the request, as the old page's 4xx responses did. Anything else may have been applied
// without an acknowledgement, so the caller keeps the request and its key for a retry.
const refusals = new Set([
  Code.InvalidArgument,
  Code.FailedPrecondition,
  Code.OutOfRange,
  Code.Unauthenticated,
  Code.PermissionDenied,
  Code.NotFound,
  Code.AlreadyExists,
  Code.Aborted,
  Code.ResourceExhausted,
]);

export function isRefusal(error: unknown): boolean {
  return error instanceof ConnectError && refusals.has(error.code);
}

const threadKey = (boardId: string, threadId: string) => JSON.stringify([boardId, threadId]);

export function leaseRecord(boardId: string, threadId: string): LeaseRecord | undefined {
  return leaseRecords.get(threadKey(boardId, threadId));
}

export function ensureLeaseRecord(boardId: string, threadId: string): LeaseRecord {
  const key = threadKey(boardId, threadId);
  let record = leaseRecords.get(key);
  if (!record) {
    record = {};
    leaseRecords.set(key, record);
  }
  return record;
}

export function statusDraft(boardId: string, threadId: string): StatusDraft | undefined {
  return statusDrafts.get(threadKey(boardId, threadId));
}

export function setStatusDraft(boardId: string, threadId: string, draft: StatusDraft | undefined): void {
  if (draft) statusDrafts.set(threadKey(boardId, threadId), draft);
  else statusDrafts.delete(threadKey(boardId, threadId));
}

export function editDraft(boardId: string, threadId: string, kind: EditKind): EditDraft | undefined {
  return editDrafts.get(JSON.stringify([boardId, threadId, kind]));
}

export function ensureEditDraft(boardId: string, threadId: string, kind: EditKind): EditDraft {
  const key = JSON.stringify([boardId, threadId, kind]);
  let draft = editDrafts.get(key);
  if (!draft) {
    draft = { open: false, value: '' };
    editDrafts.set(key, draft);
  }
  return draft;
}

// One write owner per permission answer, so a retried answer reuses its key.
export function permissionOwner(request: unknown): { owner: object; done: () => void } {
  const key = signature(request);
  let owner = permissionOwners.get(key);
  if (!owner) {
    owner = {};
    permissionOwners.set(key, owner);
    if (permissionOwners.size > permissionOwnerLimit) {
      permissionOwners.delete(permissionOwners.keys().next().value!);
    }
  }
  return { owner, done: () => permissionOwners.delete(key) };
}

export function leaseMatches(lease: board.Lease | undefined, record: LeaseRecord | undefined): boolean {
  return Boolean(lease && record?.lease && lease.holder === record.lease.holder && lease.epoch === record.lease.epoch);
}

// The lease is the one this tab claimed, it is still running, and no refused change awaits a refresh.
export function leaseHeldHere(
  lease: board.Lease | undefined,
  record: LeaseRecord | undefined,
  viewer: string,
  now = Date.now(),
): boolean {
  return (
    leaseMatches(lease, record) &&
    Number(lease!.expiresAtMs) > now &&
    lease!.holder === viewer &&
    !record!.validationRequired
  );
}

// Forgets a recorded lease once Board shows it replaced, as the old page did on every render.
export function observeLease(lease: board.Lease | undefined, record: LeaseRecord | undefined): void {
  if (!record?.lease) return;
  if (leaseMatches(lease, record)) {
    record.observed = true;
  } else if (record.observed || (lease && lease.epoch > record.lease.epoch)) {
    delete record.lease;
    delete record.observed;
  }
}

// Test support: a fresh tab.
export function resetTabState(): void {
  pendingWrites = new WeakMap();
  leaseRecords = new Map();
  statusDrafts = new Map();
  editDrafts = new Map();
  permissionOwners = new Map();
}
