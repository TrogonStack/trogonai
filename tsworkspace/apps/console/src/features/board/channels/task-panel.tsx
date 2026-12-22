import type { board } from '@trogonai/proto';
import { useState, type FormEvent, type ReactNode } from 'react';

import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';
import { Textarea } from '@/components/ui/textarea';

import {
  formatTime,
  hasLiveLease,
  isRejection,
  leaseHeldBy,
  pendingPermission,
  permissionChoiceLabel,
  taskIds,
  taskStatusActions,
  taskStatusAllowed,
  type TaskStatusKind,
} from './model';
import { failure, useNotify } from './notice';
import { useChangeTask, useIdempotencyKey } from './queries';
import { TerminalPanel } from './terminal-panel';

type ChangeTaskRequest = Parameters<ReturnType<typeof useChangeTask>['mutateAsync']>[0];
type TaskAction = NonNullable<ChangeTaskRequest['action']>;

const statusKinds = Object.keys(taskStatusActions) as TaskStatusKind[];

function Detail({ name, children }: { name: string; children: ReactNode }) {
  return (
    <>
      <dt className="text-muted-foreground text-xs">{name}</dt>
      <dd className="text-[13px] break-words">{children}</dd>
    </>
  );
}

export function TaskPanel({ boardId, thread, viewer }: { boardId: string; thread: board.Thread; viewer: string }) {
  const task = thread.task!;
  const access = thread.taskAccess;
  const notify = useNotify();
  const change = useChangeTask(boardId);
  const idempotency = useIdempotencyKey();
  const [editor, setEditor] = useState<'none' | 'assignment' | 'needs'>('none');
  const [editorValue, setEditorValue] = useState('');
  const [leaseSeconds, setLeaseSeconds] = useState('60');
  const [status, setStatus] = useState<TaskStatusKind>();
  const [reason, setReason] = useState('');
  const [verified, setVerified] = useState(false);

  const perform = async (action: TaskAction, saved: string): Promise<boolean> => {
    try {
      await change.mutateAsync({
        boardId,
        taskId: task.id,
        idempotencyKey: idempotency.take(
          JSON.stringify([task.id, action.case, action.value], (_k, v) => (typeof v === 'bigint' ? v.toString() : v)),
        ),
        action,
      });
      idempotency.release();
      notify(saved);
      return true;
    } catch (error) {
      notify(failure(error), true);
      return false;
    }
  };

  const now = Date.now();
  const lease = task.lease;
  const live = hasLiveLease(task, now);
  const heldHere = leaseHeldBy(task, viewer, now);
  const permission = pendingPermission(task, now);
  const seconds = Number(leaseSeconds);
  const leaseMs = BigInt(Math.max(1, Number.isFinite(seconds) ? Math.floor(seconds) : 1) * 1000);

  const openEditor = (kind: 'assignment' | 'needs') => {
    setEditor(kind);
    setEditorValue(kind === 'assignment' ? (task.assignee ?? '') : task.needs.join(' '));
  };

  const saveEditor = async (event: FormEvent) => {
    event.preventDefault();
    if (editor === 'assignment') {
      const assignee = editorValue.trim();
      if (assignee === (task.assignee ?? '')) return setEditor('none');
      if (
        await perform(
          { case: 'assign', value: { assignee: assignee || undefined } },
          assignee ? 'Assignment saved.' : 'Task unassigned.',
        )
      ) {
        setEditor('none');
      }
    } else if (editor === 'needs') {
      let needs: string[];
      try {
        needs = taskIds(editorValue);
      } catch (error) {
        notify(failure(error), true);
        return;
      }
      if ([...needs].sort().join(' ') === [...task.needs].sort().join(' ')) return setEditor('none');
      if (await perform({ case: 'needs', value: { needs } }, 'Dependencies saved.')) setEditor('none');
    }
  };

  const statusEpoch = (kind: TaskStatusKind) =>
    kind === 'complete' || kind === 'fail' || (kind === 'block' && task.state === 'claimed') ? lease?.epoch : undefined;

  const statusAction = (kind: TaskStatusKind, text: string): TaskAction => {
    const epoch = statusEpoch(kind);
    switch (kind) {
      case 'complete':
        return { case: 'complete', value: { epoch: epoch ?? 0n } };
      case 'fail':
        return { case: 'fail', value: { epoch: epoch ?? 0n, reason: text } };
      case 'block':
        return { case: 'block', value: { epoch, reason: text } };
      case 'unblock':
        return { case: 'unblock', value: {} };
      case 'reopen':
        return { case: 'reopen', value: {} };
      case 'cancel':
        return { case: 'cancel', value: {} };
    }
  };

  const chooseStatus = (kind: TaskStatusKind) => {
    const spec = taskStatusActions[kind];
    if (spec.reason || spec.confirm) {
      setStatus(kind);
      setReason('');
    } else {
      void perform(statusAction(kind, ''), spec.saved);
    }
  };

  const confirmStatus = async (event: FormEvent) => {
    event.preventDefault();
    if (!status) return;
    const spec = taskStatusActions[status];
    if (spec.reason && !reason.trim()) return notify('Enter a reason.', true);
    if (await perform(statusAction(status, reason), spec.saved)) setStatus(undefined);
  };

  const answer = (option: board.TaskPermissionOption | undefined) => {
    if (!permission) return;
    void perform(
      {
        case: 'answerPermission',
        value: {
          requestId: permission.requestId,
          epoch: permission.epoch,
          session: permission.session,
          toolCall: permission.toolCall,
          optionId: option?.optionId ?? '',
          cancelled: !option,
        },
      },
      option ? 'Decision recorded by Board. Delivery to the agent is unconfirmed.' : 'Cancellation recorded by Board.',
    ).then((done) => done && setVerified(false));
  };

  const answered = task.permission?.responseCancelled
    ? `Canceled for ${task.permission.toolCall}`
    : task.permission?.responseOptionId
      ? `${
          task.permission.options.find((option) => option.optionId === task.permission!.responseOptionId)
            ? permissionChoiceLabel(
                task.permission.options.find((option) => option.optionId === task.permission!.responseOptionId)!,
              )
            : task.permission.responseOptionId
        } for ${task.permission.toolCall}`
      : undefined;
  const run = task.liveRun;
  const claimed = Boolean(access?.canClaim);
  const canEdit = Boolean(access?.canAssign || access?.canEditNeeds);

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
        {run && live ? (
          <>
            {run.checkout ? <Detail name="Checkout">{run.checkout}</Detail> : null}
            {run.machine ? <Detail name="Machine">{run.machine}</Detail> : null}
            {run.agent ? <Detail name="Agent">{run.agent}</Detail> : null}
            <Detail name="Liveness">{permission ? 'Waiting for permission' : run.liveness}</Detail>
            {run.terminal ? <Detail name="Terminal">{run.terminal}</Detail> : null}
            {run.diff ? <Detail name="Diff">{run.diff}</Detail> : null}
            {run.result ? <Detail name="Result">{run.result}</Detail> : null}
          </>
        ) : task.session ? (
          <Detail name="Liveness">Recorded session only</Detail>
        ) : null}
      </dl>

      <TerminalPanel boardId={boardId} thread={thread} />

      {canEdit ? (
        <section aria-label="Edit task" className="flex flex-col gap-2">
          {editor === 'none' ? (
            <div className="flex flex-wrap gap-2">
              {access?.canAssign ? (
                <Button size="sm" variant="outline" onClick={() => openEditor('assignment')}>
                  Change assignment
                </Button>
              ) : null}
              {access?.canAssign && task.assignee ? (
                <Button
                  size="sm"
                  variant="outline"
                  onClick={() => void perform({ case: 'assign', value: {} }, 'Task unassigned.')}
                >
                  Unassign task
                </Button>
              ) : null}
              {access?.canEditNeeds ? (
                <Button size="sm" variant="outline" onClick={() => openEditor('needs')}>
                  Edit dependencies
                </Button>
              ) : null}
            </div>
          ) : (
            <form
              aria-label={editor === 'assignment' ? 'Assignment' : 'Dependencies'}
              onSubmit={(event) => void saveEditor(event)}
              className="flex flex-col gap-2"
            >
              <Label htmlFor="task-editor">
                {editor === 'assignment' ? 'Assignee actor ID' : 'Dependency task IDs'}
              </Label>
              <Input
                id="task-editor"
                value={editorValue}
                autoComplete="off"
                placeholder={
                  editor === 'assignment' ? 'Leave empty to unassign' : 'Task IDs separated by spaces or commas'
                }
                onChange={(event) => setEditorValue(event.target.value)}
              />
              <div className="flex gap-2">
                <Button type="submit" size="sm" disabled={change.isPending}>
                  {editor === 'assignment' ? 'Save assignment' : 'Save dependencies'}
                </Button>
                <Button type="button" size="sm" variant="outline" onClick={() => setEditor('none')}>
                  {editor === 'assignment' ? 'Cancel assignment' : 'Cancel dependencies'}
                </Button>
              </div>
            </form>
          )}
        </section>
      ) : null}

      {claimed || (heldHere && access?.canManageLease) ? (
        <section aria-label="Task lease" className="flex flex-col gap-2">
          <p aria-live="polite" className="text-muted-foreground text-xs">
            {live
              ? heldHere
                ? `You hold the lease until ${formatTime(lease!.expiresAtMs)}.`
                : `${lease!.holder} holds the lease until ${formatTime(lease!.expiresAtMs)}.`
              : 'No active lease.'}
          </p>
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
          <div className="flex flex-wrap gap-2">
            {claimed ? (
              <Button size="sm" onClick={() => void perform({ case: 'claim', value: { leaseMs } }, 'Task claimed.')}>
                Claim task
              </Button>
            ) : null}
            {heldHere && access?.canManageLease ? (
              <>
                <Button
                  size="sm"
                  variant="outline"
                  onClick={() =>
                    void perform({ case: 'renew', value: { epoch: lease!.epoch, leaseMs } }, 'Lease renewed.')
                  }
                >
                  Renew lease
                </Button>
                <Button
                  size="sm"
                  variant="outline"
                  onClick={() => void perform({ case: 'release', value: { epoch: lease!.epoch } }, 'Task released.')}
                >
                  Release task
                </Button>
              </>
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
              checked={verified && Boolean(access?.canAnswerPermission)}
              disabled={!access?.canAnswerPermission}
              onChange={(event) => setVerified(event.target.checked)}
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
                disabled={!access?.canAnswerPermission || !(isRejection(option) || verified)}
                onClick={() => answer(option)}
              >
                {permissionChoiceLabel(option)}
              </Button>
            ))}
            <Button
              size="sm"
              variant="outline"
              disabled={!access?.canAnswerPermission}
              onClick={() => answer(undefined)}
            >
              Cancel request
            </Button>
          </div>
        </section>
      ) : null}

      {statusKinds.some((kind) => taskStatusAllowed(kind, thread, viewer, now)) || status ? (
        <section aria-label="Task status actions" className="flex flex-col gap-2">
          {status ? (
            <form
              aria-label="Confirm task status"
              onSubmit={(event) => void confirmStatus(event)}
              className="flex flex-col gap-2"
            >
              {taskStatusActions[status].reason ? (
                <>
                  <Label htmlFor="status-reason">{taskStatusActions[status].reason}</Label>
                  <Textarea
                    id="status-reason"
                    rows={2}
                    value={reason}
                    onChange={(event) => setReason(event.target.value)}
                  />
                </>
              ) : null}
              <div className="flex gap-2">
                <Button type="submit" size="sm" disabled={change.isPending}>
                  {taskStatusActions[status].confirm}
                </Button>
                <Button type="button" size="sm" variant="outline" onClick={() => setStatus(undefined)}>
                  Back
                </Button>
              </div>
            </form>
          ) : (
            <div className="flex flex-wrap gap-2">
              {statusKinds
                .filter((kind) => taskStatusAllowed(kind, thread, viewer, now))
                .map((kind) => (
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
