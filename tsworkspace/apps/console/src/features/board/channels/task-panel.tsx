import type { board } from '@trogonai/proto';
import { useEffect, useReducer, useState, type FormEvent, type ReactNode } from 'react';

import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';
import { Textarea } from '@/components/ui/textarea';

import {
  formatTime,
  hasLiveLease,
  isRejection,
  pendingPermission,
  permissionChoiceLabel,
  runReference,
  taskIds,
  taskStatusActions,
  taskStatusAllowed,
  type TaskStatusKind,
} from './model';
import { failure, useNotify } from './notice';
import { useTaskWrites } from './queries';
import {
  dropWriteKey,
  editDraft,
  ensureEditDraft,
  ensureLeaseRecord,
  hasWriteKey,
  isRefusal,
  leaseHeldHere,
  leaseRecord,
  observeLease,
  permissionOwner,
  setStatusDraft,
  statusDraft,
  writeKey,
  type EditKind,
  type LeaseKind,
  type StatusDraft,
  type TaskAction,
} from './tab-state';
import { TerminalPanel } from './terminal-panel';

const statusKinds = Object.keys(taskStatusActions) as TaskStatusKind[];
const editKinds: EditKind[] = ['assignment', 'needs'];
const maxTimer = 2_147_483_647;

const retryLabels: Record<TaskStatusKind, string> = {
  complete: 'Retry completion',
  fail: 'Retry failure',
  block: 'Retry block',
  unblock: 'Retry unblock',
  reopen: 'Retry reopen',
  cancel: 'Retry cancellation',
};

const editLabels = {
  assignment: {
    open: 'Change assignment',
    form: 'Assignment',
    field: 'Assignee actor ID',
    placeholder: 'Leave empty to unassign',
    save: 'Save assignment',
    cancel: 'Cancel assignment',
  },
  needs: {
    open: 'Edit dependencies',
    form: 'Dependencies',
    field: 'Dependency task IDs',
    placeholder: 'Task IDs separated by spaces or commas',
    save: 'Save dependencies',
    cancel: 'Cancel dependencies',
  },
} as const;

function Detail({ name, children }: { name: string; children: ReactNode }) {
  return (
    <>
      <dt className="text-muted-foreground text-xs">{name}</dt>
      <dd className="text-[13px] break-words">{children}</dd>
    </>
  );
}

// A run reference is a link only when it is a plain HTTPS URL.
function RunReference({ value }: { value: string }) {
  const link = runReference(value);
  return link ? (
    <a href={link.href} target="_blank" rel="noopener noreferrer" className="underline">
      {link.href}
    </a>
  ) : (
    value
  );
}

function statusEpoch(kind: TaskStatusKind, task: board.Task): bigint | undefined {
  const usesLease = kind === 'complete' || kind === 'fail' || (kind === 'block' && task.state === 'claimed');
  return usesLease ? task.lease?.epoch : undefined;
}

function statusAction(kind: TaskStatusKind, epoch: bigint | undefined, reason: string): TaskAction {
  switch (kind) {
    case 'complete':
      return { case: 'complete', value: { epoch: epoch ?? 0n } };
    case 'fail':
      return { case: 'fail', value: { epoch: epoch ?? 0n, reason } };
    case 'block':
      return { case: 'block', value: epoch === undefined ? { reason } : { epoch, reason } };
    case 'unblock':
      return { case: 'unblock', value: {} };
    case 'reopen':
      return { case: 'reopen', value: {} };
    case 'cancel':
      return { case: 'cancel', value: {} };
  }
}

export function TaskPanel({ boardId, thread, viewer }: { boardId: string; thread: board.Thread; viewer: string }) {
  const task = thread.task!;
  const access = thread.taskAccess;
  const threadId = thread.threadId;
  const notify = useNotify();
  const writes = useTaskWrites(boardId, threadId, task.id);
  const [, rerender] = useReducer((count: number) => count + 1, 0);
  const [leaseSeconds, setLeaseSeconds] = useState('60');
  const [verification, setVerification] = useState<{ request: string; checked: boolean }>();

  const now = Date.now();
  const lease = task.lease;
  const record = leaseRecord(boardId, threadId);
  observeLease(lease, record);
  const active = Boolean(lease) && Number(lease!.expiresAtMs) > now;
  const heldHere = leaseHeldHere(lease, record, viewer, now);
  const leasePending = record?.pending;
  const allowed = (kind: TaskStatusKind) => !leasePending && taskStatusAllowed(kind, thread, heldHere);

  const draft = statusDraft(boardId, threadId);
  const unavailableReason = ({ kind, epoch }: StatusDraft) => {
    const current = leaseRecord(boardId, threadId);
    if (current?.pending) return 'A lease change is pending.';
    if (epoch !== statusEpoch(kind, task)) return 'The task lease changed.';
    const held = leaseHeldHere(task.lease, current, viewer);
    if (epoch !== undefined && !held) return 'This tab no longer holds the lease.';
    if (!taskStatusAllowed(kind, thread, held)) return 'The task or your access changed.';
    return undefined;
  };

  const live = hasLiveLease(task, now);
  const permission = pendingPermission(task, now);

  // Recheck the lease and permission deadlines without waiting for a Board event.
  const permissionDeadline = permission ? Number(permission.expiresAtMs) : Infinity;
  const leaseDeadline = active ? Number(lease!.expiresAtMs) : undefined;
  useEffect(() => {
    if (leaseDeadline === undefined) return;
    const deadline = Math.min(leaseDeadline, permissionDeadline);
    let timer: ReturnType<typeof setTimeout>;
    const arm = () => {
      const remaining = deadline - Date.now() + 25;
      if (remaining > maxTimer) {
        timer = setTimeout(arm, maxTimer);
        return;
      }
      timer = setTimeout(() => {
        rerender();
        writes.refresh().catch((error: unknown) => notify(failure(error), true));
      }, remaining);
    };
    arm();
    return () => clearTimeout(timer);
    // `writes` and `notify` are recreated on every render; the deadline alone decides the timer.
  }, [threadId, leaseDeadline, permissionDeadline]);

  const send = async (owner: object, action: TaskAction) => {
    const receipt = await writes.change({ idempotencyKey: writeKey(owner, [threadId, action]), action });
    dropWriteKey(owner);
    return receipt;
  };

  // Reads the task back after a write, as the old page did, and reports whether that read failed.
  const settle = async (saved: string) => {
    try {
      await writes.refresh();
      notify(saved);
    } catch (error) {
      notify(`${saved} Could not refresh the task. ${failure(error)}`, true);
    }
  };

  const run = (operation: () => Promise<void>) => {
    operation().catch((error: unknown) => notify(failure(error), true));
  };

  const changeLease = async (kind: LeaseKind) => {
    const target = ensureLeaseRecord(boardId, threadId);
    if (target.busy) return;
    if (!target.pending || target.pending.kind !== kind) {
      const seconds = Number(leaseSeconds);
      const leaseMs = seconds * 1000;
      if (
        kind !== 'release' &&
        (!leaseSeconds.trim() || !Number.isInteger(seconds) || !Number.isSafeInteger(leaseMs) || leaseMs <= 0)
      ) {
        throw new Error('Enter a positive lease duration in whole seconds.');
      }
      if (kind !== 'claim' && !target.lease) throw new Error('This tab holds no task lease.');
      const action: TaskAction =
        kind === 'claim'
          ? { case: 'claim', value: { leaseMs: BigInt(leaseMs) } }
          : kind === 'renew'
            ? { case: 'renew', value: { epoch: target.lease!.epoch, leaseMs: BigInt(leaseMs) } }
            : { case: 'release', value: { epoch: target.lease!.epoch } };
      target.pending = { kind, action };
    }
    target.busy = true;
    rerender();
    try {
      let receipt: board.WriteResponse;
      try {
        receipt = await send(target, target.pending.action);
      } catch (error) {
        // A refused change awaits a fresh read before this tab may use its lease again;
        // a lost acknowledgement keeps the exact request for a retry.
        if (isRefusal(error)) {
          delete target.pending;
          dropWriteKey(target);
          target.validationRequired = true;
        }
        rerender();
        await writes
          .refresh()
          .then(() => delete target.validationRequired)
          .catch(() => undefined);
        throw error;
      }
      delete target.pending;
      if (kind === 'release') {
        delete target.lease;
        delete target.observed;
      } else {
        target.lease = receipt.lease;
        target.observed = false;
      }
      await settle({ claim: 'Task claimed.', renew: 'Lease renewed.', release: 'Task released.' }[kind]);
      delete target.validationRequired;
    } finally {
      target.busy = false;
      rerender();
    }
  };

  const chooseStatus = (kind: TaskStatusKind) => {
    if (!allowed(kind) || draft) return;
    setStatusDraft(boardId, threadId, { kind, epoch: statusEpoch(kind, task), reason: '' });
    rerender();
    if (!taskStatusActions[kind].confirm) run(changeStatus);
  };

  const changeStatus = async () => {
    const current = statusDraft(boardId, threadId);
    if (!current || current.busy) return;
    if (unavailableReason(current)) {
      if (!current.action && !taskStatusActions[current.kind].confirm) setStatusDraft(boardId, threadId, undefined);
      rerender();
      return;
    }
    if (!current.action) {
      if (taskStatusActions[current.kind].reason && !current.reason.trim()) throw new Error('Enter a reason.');
      current.action = statusAction(current.kind, current.epoch, current.reason);
    }
    current.busy = true;
    rerender();
    try {
      try {
        await send(current, current.action);
      } catch (error) {
        if (isRefusal(error)) {
          delete current.action;
          dropWriteKey(current);
          if (!taskStatusActions[current.kind].confirm) setStatusDraft(boardId, threadId, undefined);
        }
        await writes.refresh().catch(() => undefined);
        throw error;
      }
      setStatusDraft(boardId, threadId, undefined);
      await settle(taskStatusActions[current.kind].saved);
    } finally {
      current.busy = false;
      rerender();
    }
  };

  const dismissStatus = () => {
    if (!draft || draft.busy) return;
    setStatusDraft(boardId, threadId, undefined);
    dropWriteKey(draft);
    rerender();
  };

  const openEdit = (kind: EditKind) => {
    const edit = ensureEditDraft(boardId, threadId, kind);
    edit.value = kind === 'assignment' ? (task.assignee ?? '') : task.needs.join(' ');
    edit.original = kind === 'assignment' ? edit.value : [...task.needs].sort().join(' ');
    edit.open = true;
    rerender();
  };

  const saveEdit = async (kind: EditKind, value: string) => {
    const edit = ensureEditDraft(boardId, threadId, kind);
    if (edit.busy) return;
    edit.value = value;
    edit.open = true;
    const assignee = value.trim();
    const action: TaskAction =
      kind === 'assignment'
        ? { case: 'assign', value: assignee ? { assignee } : {} }
        : { case: 'needs', value: { needs: taskIds(value) } };
    const desired = kind === 'assignment' ? assignee : taskIds(value).sort().join(' ');
    const current = kind === 'assignment' ? (task.assignee ?? '') : [...task.needs].sort().join(' ');
    if ((desired === edit.original || desired === current) && !hasWriteKey(edit)) {
      edit.open = false;
      edit.value = '';
      rerender();
      return;
    }
    edit.busy = true;
    rerender();
    try {
      try {
        await send(edit, action);
      } catch (error) {
        if (isRefusal(error)) dropWriteKey(edit);
        await writes.refresh().catch(() => undefined);
        throw error;
      }
      edit.open = false;
      edit.value = '';
      await settle(kind === 'needs' ? 'Dependencies saved.' : assignee ? 'Assignment saved.' : 'Task unassigned.');
    } finally {
      edit.busy = false;
      rerender();
    }
  };

  const cancelEdit = (kind: EditKind) => {
    const edit = ensureEditDraft(boardId, threadId, kind);
    if (edit.busy) return;
    edit.open = false;
    dropWriteKey(edit);
    rerender();
  };

  const unassign = () => {
    ensureEditDraft(boardId, threadId, 'assignment').original = task.assignee ?? '';
    run(() => saveEdit('assignment', ''));
  };

  // The verification applies to one request; a new request or lost access clears it.
  const canAnswer = Boolean(access?.canAnswerPermission);
  const permissionRequest =
    permission &&
    JSON.stringify([
      boardId,
      threadId,
      String(permission.epoch),
      permission.session,
      permission.toolCall,
      permission.requestId,
    ]);
  if (verification && (!canAnswer || verification.request !== permissionRequest)) setVerification(undefined);
  const verified = canAnswer && verification?.request === permissionRequest && Boolean(verification?.checked);
  const canChoose = (option: board.TaskPermissionOption) => isRejection(option) || verified;

  const answer = async (choice: board.TaskPermissionOption | undefined) => {
    const current = pendingPermission(task);
    if (!current || current !== permission || !canAnswer) return;
    if (choice && !canChoose(choice)) return;
    const value = {
      requestId: current.requestId,
      epoch: current.epoch,
      session: current.session,
      toolCall: current.toolCall,
      optionId: choice?.optionId ?? '',
      cancelled: !choice,
    };
    const { owner, done } = permissionOwner([boardId, threadId, value]);
    await send(owner, { case: 'answerPermission', value });
    done();
    setVerification(undefined);
    await settle(
      choice ? 'Decision recorded by Board. Delivery to the agent is unconfirmed.' : 'Cancellation recorded by Board.',
    );
  };

  const answered = task.permission?.responseCancelled
    ? `Canceled for ${task.permission.toolCall}`
    : task.permission?.responseOptionId
      ? `${(() => {
          const option = task.permission.options.find((item) => item.optionId === task.permission!.responseOptionId);
          return option ? permissionChoiceLabel(option) : task.permission.responseOptionId;
        })()} for ${task.permission.toolCall}`
      : undefined;
  const liveRun = task.liveRun;

  const leaseBusy = Boolean(record?.busy || draft?.action);
  const showClaim = leasePending
    ? leasePending.kind === 'claim'
    : Boolean(access?.canClaim) && !record?.validationRequired;
  const showRenew = leasePending ? leasePending.kind === 'renew' : heldHere && Boolean(access?.canManageLease);
  const showRelease = leasePending ? leasePending.kind === 'release' : heldHere && Boolean(access?.canManageLease);
  const leaseStatus =
    leasePending?.kind === 'claim'
      ? 'Claim acknowledgement pending.'
      : lease && !active
        ? 'Lease expired.'
        : heldHere
          ? 'Claimed in this tab.'
          : active
            ? lease!.holder === viewer
              ? 'Claimed in another tab.'
              : `Claimed by ${lease!.holder}.`
            : '';

  const canEdit = Boolean(access?.canAssign || access?.canEditNeeds);
  const assignmentOpen = Boolean(editDraft(boardId, threadId, 'assignment')?.open);
  const availableStatus = statusKinds.filter(allowed);

  return (
    <section aria-labelledby="task-details-title" className="border-border flex flex-col gap-3 rounded-lg border p-3">
      <h3 id="task-details-title" className="text-sm font-semibold">
        Task details
      </h3>
      <dl className="grid grid-cols-[8rem_1fr] gap-x-3 gap-y-1">
        <Detail name="Task ID">{task.id}</Detail>
        <Detail name="State">
          <Badge variant="outline">{task.state}</Badge>
        </Detail>
        <Detail name="Attempts">{String(task.attempts)}</Detail>
        {task.assignee ? <Detail name="Assignee">{task.assignee}</Detail> : null}
        {task.needs.length > 0 ? <Detail name="Depends on">{task.needs.join(', ')}</Detail> : null}
        {lease && lease.epoch > 0n ? (
          <Detail name="Lease">
            {lease.holder} until {formatTime(lease.expiresAtMs)} (epoch {String(lease.epoch)})
          </Detail>
        ) : null}
        {task.reason ? <Detail name="Reason">{task.reason}</Detail> : null}
        {task.session ? <Detail name="Session">{task.session}</Detail> : null}
        {answered ? <Detail name="Permission">{answered}</Detail> : null}
        {liveRun && live ? (
          <>
            {liveRun.checkout ? <Detail name="Checkout">{liveRun.checkout}</Detail> : null}
            {liveRun.machine ? <Detail name="Machine">{liveRun.machine}</Detail> : null}
            {liveRun.agent ? <Detail name="Agent">{liveRun.agent}</Detail> : null}
            <Detail name="Liveness">{permission ? 'Waiting for permission' : liveRun.liveness}</Detail>
            {liveRun.terminal ? (
              <Detail name="Terminal">
                <RunReference value={liveRun.terminal} />
              </Detail>
            ) : null}
            {liveRun.diff ? (
              <Detail name="Diff">
                <RunReference value={liveRun.diff} />
              </Detail>
            ) : null}
            {liveRun.result ? (
              <Detail name="Result">
                <RunReference value={liveRun.result} />
              </Detail>
            ) : null}
          </>
        ) : task.session ? (
          <Detail name="Liveness">Recorded session only</Detail>
        ) : null}
      </dl>

      <TerminalPanel boardId={boardId} thread={thread} />

      {canEdit ? (
        <section aria-label="Edit task" className="flex flex-col gap-2">
          <div className="flex flex-wrap gap-2">
            {editKinds.map((kind) => {
              const permitted = kind === 'assignment' ? access?.canAssign : access?.canEditNeeds;
              if (!permitted || editDraft(boardId, threadId, kind)?.open) return null;
              return (
                <Button key={kind} size="sm" variant="outline" onClick={() => openEdit(kind)}>
                  {editLabels[kind].open}
                </Button>
              );
            })}
            {access?.canAssign && task.assignee && !assignmentOpen ? (
              <Button size="sm" variant="outline" onClick={unassign}>
                Unassign task
              </Button>
            ) : null}
          </div>
          {editKinds.map((kind) => {
            const permitted = kind === 'assignment' ? access?.canAssign : access?.canEditNeeds;
            const edit = editDraft(boardId, threadId, kind);
            if (!permitted || !edit?.open) return null;
            const labels = editLabels[kind];
            const id = `task-${kind}`;
            return (
              <form
                key={kind}
                aria-label={labels.form}
                onSubmit={(event: FormEvent) => {
                  event.preventDefault();
                  run(() => saveEdit(kind, edit.value));
                }}
                className="flex flex-col gap-2"
              >
                <Label htmlFor={id}>{labels.field}</Label>
                <Input
                  id={id}
                  value={edit.value}
                  autoComplete="off"
                  autoFocus
                  disabled={edit.busy}
                  placeholder={labels.placeholder}
                  onChange={(event) => {
                    edit.value = event.target.value;
                    rerender();
                  }}
                />
                <div className="flex gap-2">
                  <Button type="submit" size="sm" disabled={edit.busy}>
                    {labels.save}
                  </Button>
                  <Button
                    type="button"
                    size="sm"
                    variant="outline"
                    disabled={edit.busy}
                    onClick={() => cancelEdit(kind)}
                  >
                    {labels.cancel}
                  </Button>
                </div>
              </form>
            );
          })}
        </section>
      ) : null}

      {lease || showClaim || showRenew || showRelease ? (
        <section aria-label="Task lease" className="flex flex-col gap-2">
          <p aria-live="polite" className="text-muted-foreground text-xs">
            {leaseStatus}
          </p>
          {showClaim || showRenew ? (
            <div className="flex flex-col gap-1">
              <Label htmlFor="lease-seconds">Lease duration (seconds)</Label>
              <Input
                id="lease-seconds"
                type="number"
                min={1}
                step={1}
                value={leaseSeconds}
                onChange={(event) => setLeaseSeconds(event.target.value)}
              />
            </div>
          ) : null}
          <div className="flex flex-wrap gap-2">
            {showClaim ? (
              <Button size="sm" disabled={leaseBusy} onClick={() => run(() => changeLease('claim'))}>
                {leasePending?.kind === 'claim' ? 'Retry claim' : 'Claim task'}
              </Button>
            ) : null}
            {showRenew ? (
              <Button size="sm" variant="outline" disabled={leaseBusy} onClick={() => run(() => changeLease('renew'))}>
                {leasePending?.kind === 'renew' ? 'Retry renew' : 'Renew lease'}
              </Button>
            ) : null}
            {showRelease ? (
              <Button
                size="sm"
                variant="outline"
                disabled={leaseBusy}
                onClick={() => run(() => changeLease('release'))}
              >
                {leasePending?.kind === 'release' ? 'Retry release' : 'Release task'}
              </Button>
            ) : null}
          </div>
        </section>
      ) : null}

      {permission ? (
        <section aria-label="Pending agent permission" className="flex flex-col gap-2">
          <h4 className="text-[13px] font-semibold">Agent permission request</h4>
          <p aria-live="polite" className="text-[13px]">
            {`Session ${permission.session} is waiting on tool call ${permission.toolCall} until ${new Date(Number(permission.expiresAtMs)).toLocaleTimeString()}.`}
          </p>
          <pre className="bg-muted overflow-auto rounded-md p-2 font-mono text-[12px] whitespace-pre-wrap">
            {permission.operation.trim()
              ? `Partial summary from the agent:\n${permission.operation}`
              : 'Operation details unavailable.'}
          </pre>
          <p className="text-muted-foreground text-xs">
            Board omits raw input. Check the full operation in a trusted source before approving it. An "always" choice
            may apply to future calls according to the agent's policy.
          </p>
          <label className="flex items-center gap-2 text-[13px]">
            <input
              type="checkbox"
              checked={verified}
              disabled={!canAnswer}
              onChange={(event) => setVerification({ request: permissionRequest!, checked: event.target.checked })}
            />
            I independently verified the action, arguments and target.
          </label>
          <p className="text-muted-foreground text-xs">
            Board records your decision. Delivery to the agent is unconfirmed.
          </p>
          <div className="flex flex-wrap gap-2">
            {permission.options.map((option) => (
              <Button
                key={option.optionId}
                size="sm"
                variant="outline"
                disabled={!canAnswer || !canChoose(option)}
                onClick={() => run(() => answer(option))}
              >
                {permissionChoiceLabel(option)}
              </Button>
            ))}
            <Button size="sm" variant="outline" disabled={!canAnswer} onClick={() => run(() => answer(undefined))}>
              Cancel request
            </Button>
          </div>
        </section>
      ) : null}

      {availableStatus.length > 0 || draft ? (
        <section aria-label="Task status actions" className="flex flex-col gap-2">
          {draft && (taskStatusActions[draft.kind].confirm || draft.action) ? (
            <StatusForm
              draft={draft}
              unavailable={unavailableReason(draft)}
              onReason={(reason) => {
                draft.reason = reason;
                rerender();
              }}
              onConfirm={() => run(changeStatus)}
              onDismiss={dismissStatus}
            />
          ) : draft ? null : (
            <div className="flex flex-wrap gap-2">
              {availableStatus.map((kind) => (
                <Button key={kind} size="sm" variant="outline" onClick={() => chooseStatus(kind)}>
                  {taskStatusActions[kind].button}
                </Button>
              ))}
            </div>
          )}
        </section>
      ) : null}
    </section>
  );
}

function StatusForm({
  draft,
  unavailable,
  onReason,
  onConfirm,
  onDismiss,
}: {
  draft: StatusDraft;
  unavailable?: string;
  onReason: (reason: string) => void;
  onConfirm: () => void;
  onDismiss: () => void;
}) {
  const spec = taskStatusActions[draft.kind];
  return (
    <form
      aria-label="Confirm task status"
      onSubmit={(event) => {
        event.preventDefault();
        onConfirm();
      }}
      className="flex flex-col gap-2"
    >
      {unavailable ? <p role="status">This status change is unavailable. {unavailable}</p> : null}
      {spec.reason ? (
        <>
          <Label htmlFor="status-reason">{spec.reason}</Label>
          <Textarea
            id="status-reason"
            rows={2}
            autoFocus
            value={draft.reason}
            disabled={Boolean(draft.action)}
            onChange={(event) => onReason(event.target.value)}
          />
        </>
      ) : null}
      <div className="flex gap-2">
        <Button type="submit" size="sm" autoFocus={!spec.reason} disabled={draft.busy || Boolean(unavailable)}>
          {draft.action ? retryLabels[draft.kind] : spec.confirm}
        </Button>
        <Button type="button" size="sm" variant="outline" disabled={draft.busy} onClick={onDismiss}>
          {draft.action || unavailable ? 'Dismiss' : 'Back'}
        </Button>
      </div>
    </form>
  );
}
