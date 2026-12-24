import { create, type MessageInitShape } from '@bufbuild/protobuf';
import { Code, ConnectError } from '@connectrpc/connect';
import { act, fireEvent, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { board } from '@trogonai/proto';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { ensureLeaseRecord, resetTabState } from './tab-state';
import { fakeClient, fakeRest, json, message, renderInspector, thread, verifiedRun, viewer } from './test-support';

const future = () => BigInt(Date.now() + 600_000);
const open = { channel: 'general', thread: 't-1' };
const ok = () => create(board.WriteResponseSchema, { threadId: 't-1' });

const taskThread = (
  task: MessageInitShape<typeof board.TaskSchema>,
  access: MessageInitShape<typeof board.TaskLeaseAccessSchema> = {},
) =>
  thread('t-1', [message('m-1', 'Do it')], {
    task: create(board.TaskSchema, { id: 'k-1', threadId: 't-1', state: 'ready', ...(task as object) }),
    taskAccess: create(board.TaskLeaseAccessSchema, access),
  });

const withThread = (value: board.Thread, extra: Record<string, unknown> = {}) =>
  fakeClient({
    getThread: vi.fn(async (..._args: any[]) => value),
    changeTask: vi.fn(async (..._args: any[]) => ok()),
    ...extra,
  });

const held = (extra: MessageInitShape<typeof board.TaskSchema> = {}): MessageInitShape<typeof board.TaskSchema> => ({
  state: 'claimed',
  session: 's-1',
  lease: { holder: viewer, epoch: 7n, expiresAtMs: future() },
  ...(extra as object),
});

// This tab claimed the lease that `held()` shows, as a claim in this tab would have recorded it.
const claimedHere = (epoch = 7n) => {
  ensureLeaseRecord('brd-1', 't-1').lease = create(board.LeaseSchema, { holder: viewer, epoch, expiresAtMs: future() });
};

const leaseReceipt = (epoch = 7n) =>
  create(board.WriteResponseSchema, {
    threadId: 't-1',
    lease: { holder: viewer, epoch, expiresAtMs: future() },
  });

const refused = (text: string) => new ConnectError(text, Code.FailedPrecondition);

beforeEach(() => {
  localStorage.clear();
  resetTabState();
});

describe('task panel', () => {
  it('shows task details', async () => {
    const client = withThread(taskThread({ assignee: 'bob', needs: ['t-0'] }));
    renderInspector(client, open);
    const panel = await screen.findByRole('region', { name: 'Task details' });
    expect(within(panel).getByText('bob')).toBeInTheDocument();
    expect(within(panel).getByText('k-1')).toBeInTheDocument();
    expect(within(panel).getByText(/t-0/)).toBeInTheDocument();
  });

  it('claims a task with the chosen lease duration', async () => {
    const client = withThread(taskThread({}, { canClaim: true }));
    renderInspector(client, open);
    const seconds = await screen.findByLabelText('Lease duration (seconds)');
    await userEvent.clear(seconds);
    await userEvent.type(seconds, '30');
    await userEvent.click(screen.getByRole('button', { name: 'Claim task' }));
    await waitFor(() => expect(client.changeTask).toHaveBeenCalledTimes(1));
    expect(client.changeTask.mock.calls[0]![0]).toMatchObject({
      boardId: 'brd-1',
      taskId: 'k-1',
      action: { case: 'claim', value: { leaseMs: 30_000n } },
    });
    expect(await screen.findByText('Task claimed.')).toBeInTheDocument();
  });

  it('renews and releases a held lease with its epoch', async () => {
    claimedHere();
    const client = withThread(taskThread(held(), { canManageLease: true }));
    client.changeTask.mockResolvedValueOnce(leaseReceipt());
    renderInspector(client, open);
    expect(await screen.findByText('Claimed in this tab.')).toBeInTheDocument();
    await userEvent.click(screen.getByRole('button', { name: 'Renew lease' }));
    await waitFor(() => expect(client.changeTask).toHaveBeenCalledTimes(1));
    expect(client.changeTask.mock.calls[0]![0].action).toMatchObject({
      case: 'renew',
      value: { epoch: 7n, leaseMs: 60_000n },
    });
    await userEvent.click(screen.getByRole('button', { name: 'Release task' }));
    await waitFor(() => expect(client.changeTask).toHaveBeenCalledTimes(2));
    expect(client.changeTask.mock.calls[1]![0].action).toMatchObject({ case: 'release', value: { epoch: 7n } });
  });

  it('assigns, unassigns and edits dependencies', async () => {
    const client = withThread(
      taskThread(
        { assignee: 'bob', needs: ['tsk_01arz3ndektsv4rrffq69g5fav'] },
        { canAssign: true, canEditNeeds: true },
      ),
    );
    renderInspector(client, open);
    await userEvent.click(await screen.findByRole('button', { name: 'Change assignment' }));
    const editor = screen.getByRole('form', { name: 'Assignment' });
    const field = within(editor).getByRole('textbox');
    await userEvent.clear(field);
    await userEvent.type(field, 'carol');
    await userEvent.click(within(editor).getByRole('button', { name: 'Save assignment' }));
    await waitFor(() => expect(client.changeTask).toHaveBeenCalledTimes(1));
    expect(client.changeTask.mock.calls[0]![0].action).toMatchObject({ case: 'assign', value: { assignee: 'carol' } });

    await userEvent.click(screen.getByRole('button', { name: 'Unassign task' }));
    await waitFor(() => expect(client.changeTask).toHaveBeenCalledTimes(2));
    expect(client.changeTask.mock.calls[1]![0].action.value.assignee).toBeUndefined();

    await userEvent.click(screen.getByRole('button', { name: 'Edit dependencies' }));
    const needs = within(screen.getByRole('form', { name: 'Dependencies' })).getByRole('textbox');
    await userEvent.clear(needs);
    await userEvent.type(needs, 'invalid');
    await userEvent.click(screen.getByRole('button', { name: 'Save dependencies' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('task ID');
    expect(client.changeTask).toHaveBeenCalledTimes(2);
    await userEvent.clear(needs);
    await userEvent.type(needs, '#01arz3ndektsv4rrffq69g5faw, tsk_01arz3ndektsv4rrffq69g5fax');
    await userEvent.click(screen.getByRole('button', { name: 'Save dependencies' }));
    await waitFor(() => expect(client.changeTask).toHaveBeenCalledTimes(3));
    expect(client.changeTask.mock.calls[2]![0].action).toMatchObject({
      case: 'needs',
      value: { needs: ['tsk_01arz3ndektsv4rrffq69g5faw', 'tsk_01arz3ndektsv4rrffq69g5fax'] },
    });
  });

  it('offers only the status actions the viewer may take', async () => {
    claimedHere();
    const client = withThread(taskThread(held(), { canComplete: true, canCancel: true, canBlock: true }));
    renderInspector(client, open);
    const section = await screen.findByRole('region', { name: 'Task status actions' });
    expect(within(section).getByRole('button', { name: 'Complete task' })).toBeInTheDocument();
    expect(within(section).queryByRole('button', { name: 'Fail task' })).toBeNull();
    expect(within(section).queryByRole('button', { name: 'Reopen task' })).toBeNull();
  });

  it('completes immediately with the lease epoch', async () => {
    claimedHere();
    const client = withThread(taskThread(held(), { canComplete: true }));
    renderInspector(client, open);
    await userEvent.click(await screen.findByRole('button', { name: 'Complete task' }));
    await waitFor(() => expect(client.changeTask).toHaveBeenCalledTimes(1));
    expect(client.changeTask.mock.calls[0]![0].action).toMatchObject({ case: 'complete', value: { epoch: 7n } });
  });

  it('requires a reason to fail a task, then sends it', async () => {
    claimedHere();
    const client = withThread(taskThread(held(), { canManageLease: true }));
    renderInspector(client, open);
    await userEvent.click(await screen.findByRole('button', { name: 'Fail task' }));
    await userEvent.click(screen.getByRole('button', { name: 'Confirm failure' }));
    expect(await screen.findByText('Enter a reason.')).toBeInTheDocument();
    expect(client.changeTask).not.toHaveBeenCalled();
    await userEvent.type(screen.getByLabelText('Failure reason'), 'tests broke');
    await userEvent.click(screen.getByRole('button', { name: 'Confirm failure' }));
    await waitFor(() => expect(client.changeTask).toHaveBeenCalledTimes(1));
    expect(client.changeTask.mock.calls[0]![0].action).toMatchObject({
      case: 'fail',
      value: { epoch: 7n, reason: 'tests broke' },
    });
  });

  it('goes back from a confirmation without sending', async () => {
    const client = withThread(taskThread({}, { canCancel: true }));
    renderInspector(client, open);
    await userEvent.click(await screen.findByRole('button', { name: 'Cancel task' }));
    await userEvent.click(screen.getByRole('button', { name: 'Back' }));
    expect(client.changeTask).not.toHaveBeenCalled();
    expect(screen.getByRole('button', { name: 'Cancel task' })).toBeInTheDocument();
  });

  it('reopens and unblocks', async () => {
    const client = withThread(taskThread({ state: 'blocked' }, { canReopen: true, canUnblock: true }));
    renderInspector(client, open);
    await userEvent.click(await screen.findByRole('button', { name: 'Unblock task' }));
    await userEvent.click(screen.getByRole('button', { name: 'Reopen task' }));
    await waitFor(() => expect(client.changeTask).toHaveBeenCalledTimes(2));
    expect(client.changeTask.mock.calls.map((call) => call[0].action.case)).toEqual(['unblock', 'reopen']);
  });

  it('reports a failed change', async () => {
    const client = withThread(taskThread({}, { canClaim: true }), {
      changeTask: vi.fn(async (..._args: any[]) => {
        throw new Error('stale epoch');
      }),
    });
    renderInspector(client, open);
    await userEvent.click(await screen.findByRole('button', { name: 'Claim task' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('stale epoch');
  });
});

describe('agent permission', () => {
  const permissionTask = () =>
    held({
      permission: create(board.TaskPermissionSchema, {
        requestId: 'req-1',
        epoch: 7n,
        session: 's-1',
        toolCall: 'call-9',
        operation: 'rm -rf build',
        expiresAtMs: future(),
        options: [
          { optionId: 'allow', kind: 'allow_once', label: 'Allow' },
          { optionId: 'deny', kind: 'reject_once', label: 'Deny' },
        ],
      }),
    });

  it('requires the verification checkbox before approving but never before rejecting', async () => {
    const client = withThread(taskThread(permissionTask(), { canAnswerPermission: true }));
    renderInspector(client, open);
    const section = await screen.findByRole('region', { name: 'Pending agent permission' });
    expect(within(section).getByText(/rm -rf build/)).toBeInTheDocument();
    const approve = within(section).getByRole('button', { name: /Allow once/ });
    const reject = within(section).getByRole('button', { name: /Reject once/ });
    expect(approve).toBeDisabled();
    expect(reject).toBeEnabled();
    await userEvent.click(within(section).getByRole('checkbox'));
    expect(approve).toBeEnabled();
    await userEvent.click(approve);
    await waitFor(() => expect(client.changeTask).toHaveBeenCalledTimes(1));
    expect(client.changeTask.mock.calls[0]![0].action).toMatchObject({
      case: 'answerPermission',
      value: { requestId: 'req-1', epoch: 7n, session: 's-1', toolCall: 'call-9', optionId: 'allow', cancelled: false },
    });
  });

  it('cancels a request', async () => {
    const client = withThread(taskThread(permissionTask(), { canAnswerPermission: true }));
    renderInspector(client, open);
    await userEvent.click(await screen.findByRole('button', { name: 'Cancel request' }));
    await waitFor(() => expect(client.changeTask).toHaveBeenCalledTimes(1));
    expect(client.changeTask.mock.calls[0]![0].action.value).toMatchObject({ optionId: '', cancelled: true });
  });

  it('disables answers without permission', async () => {
    const client = withThread(taskThread(permissionTask(), {}));
    renderInspector(client, open);
    expect(await screen.findByRole('button', { name: /Reject once/ })).toBeDisabled();
    expect(screen.getByRole('checkbox', { name: /independently verified/ })).toBeDisabled();
  });

  it('hides an expired request', async () => {
    const task = permissionTask();
    task.permission!.expiresAtMs = 1n;
    renderInspector(withThread(taskThread(task, { canAnswerPermission: true })), open);
    await screen.findByRole('region', { name: 'Task details' });
    expect(screen.queryByRole('region', { name: 'Pending agent permission' })).toBeNull();
  });
});

describe('terminal controls', () => {
  const running = () =>
    taskThread(held({ liveRun: { liveness: 'running', terminal: 'sandbox-terminal:lease-1:term-1' } }));
  const serveStatus = (status: object) => {
    const fetch = vi.fn(async () => new Response(JSON.stringify(status)));
    vi.stubGlobal('fetch', fetch);
    return fetch;
  };
  afterEach(() => vi.unstubAllGlobals());

  it('offers the terminal for a live task when the Console can open it', async () => {
    serveStatus({ state: 'ready', credentials: 'proxy', terminal: true });
    const task = running().task!;
    const held = {
      epoch: task.lease!.epoch.toString(),
      session: task.session!,
      terminal: 'sandbox-terminal:lease-1:term-1',
    };
    const rest = fakeRest(() => json(verifiedRun(held)));
    renderInspector(withThread(running()), open, rest);
    expect(await screen.findByRole('button', { name: 'View terminal' })).toBeInTheDocument();
  });

  for (const [name, status] of [
    ['in direct sign-in, which forwards Board calls but cannot open the terminal yet', { terminal: false }],
    ['when the status does not report the terminal', {}],
  ] as const) {
    it(`hides the terminal ${name}`, async () => {
      const fetch = serveStatus({ state: 'ready', credentials: 'server', ...status });
      renderInspector(withThread(running()), open);
      await screen.findByRole('region', { name: 'Task details' });
      await waitFor(() => expect(fetch).toHaveBeenCalled());
      expect(screen.queryByRole('region', { name: 'Sandbox terminal' })).toBeNull();
      expect(screen.queryByRole('button', { name: 'View terminal' })).toBeNull();
    });
  }
});

describe('task changes across refreshes', () => {
  const click = async (name: string | RegExp) => userEvent.click(await screen.findByRole('button', { name }));

  it.each(['Renew lease', 'Release task', 'Fail task', 'Allow once'])(
    'retries %s without duplicating an unacknowledged change',
    async (name) => {
      const task = held({
        permission: create(board.TaskPermissionSchema, {
          requestId: 'req',
          epoch: 7n,
          session: 's-1',
          toolCall: 'edit',
          expiresAtMs: future(),
          options: [{ optionId: 'allow', kind: 'allow_once', label: 'Allow' }],
        }),
      });
      claimedHere();
      const changeTask = vi
        .fn()
        .mockRejectedValueOnce(new Error('Lost acknowledgement'))
        .mockResolvedValue(name === 'Renew lease' ? leaseReceipt() : ok());
      renderInspector(
        withThread(taskThread(task, { canManageLease: true, canAnswerPermission: true }), { changeTask }),
        open,
      );
      if (name === 'Allow once') await userEvent.click(await screen.findByLabelText(/independently verified/));
      if (name === 'Fail task') {
        await click(name);
        await userEvent.type(screen.getByLabelText('Failure reason'), 'Build failed');
      }
      const action = name === 'Fail task' ? 'Confirm failure' : new RegExp(name);
      await click(action);
      expect(await screen.findByRole('alert')).toHaveTextContent('Lost acknowledgement');
      if (name === 'Fail task') {
        expect(screen.getByLabelText('Failure reason')).toHaveValue('Build failed');
        expect(screen.getByLabelText('Failure reason')).toBeDisabled();
        expect(screen.getByRole('button', { name: 'Dismiss' })).toBeVisible();
      }
      const retry = { 'Renew lease': 'Retry renew', 'Release task': 'Retry release', 'Fail task': 'Retry failure' }[
        name
      ];
      await click(retry ?? action);
      await waitFor(() => expect(changeTask).toHaveBeenCalledTimes(2));
      const request = changeTask.mock.calls[0]![0];
      expect(request.idempotencyKey).toBeTruthy();
      expect(request.action.value.epoch).toBe(7n);
      expect(changeTask.mock.calls[1]![0]).toEqual(request);
      if (name === 'Allow once')
        await waitFor(() => expect(screen.getByLabelText(/independently verified/)).not.toBeChecked());
    },
  );

  it('reloads a replaced lease after stale release and removes the previous holder controls', async () => {
    claimedHere();
    const client = withThread(taskThread(held(), { canManageLease: true }));
    client.changeTask.mockImplementationOnce(async () => {
      client.getThread.mockResolvedValue(
        taskThread(held({ lease: create(board.LeaseSchema, { epoch: 8n, holder: 'bob', expiresAtMs: future() }) }), {
          canManageLease: true,
        }),
      );
      throw refused('Current lease required');
    });
    renderInspector(client, open);
    await click('Release task');
    expect(await screen.findByText(/bob until/)).toHaveTextContent('epoch 8');
    expect(client.changeTask.mock.calls[0]![0].action.value.epoch).toBe(7n);
    expect(screen.queryByText('Release task')).not.toBeInTheDocument();
    expect(screen.queryByText('Retry release')).not.toBeInTheDocument();
    expect(screen.queryByText('Renew lease')).not.toBeInTheDocument();
    expect(screen.getByText('Claimed by bob.')).toBeVisible();
  });

  const needed = 'tsk_01arz3ndektsv4rrffq69g5fav';
  const another = 'tsk_01arz3ndektsv4rrffq69g5fa1';
  it.each([
    ['Change assignment', 'Assignee actor ID', 'assignment', 'new'],
    ['Edit dependencies', 'Dependency task IDs', 'dependencies', another],
  ])('skips unchanged %s, keeps rejected input and lets the editor cancel', async (button, label, kind, next) => {
    const client = withThread(
      taskThread({ assignee: 'bob', needs: [needed] }, { canAssign: true, canEditNeeds: true }),
    );
    client.changeTask.mockRejectedValueOnce(new Error('Change denied'));
    renderInspector(client, open);
    await click(button!);
    await click('Save ' + kind);
    expect(client.changeTask).not.toHaveBeenCalled();
    await click(button!);
    const input = screen.getByLabelText(label!);
    await userEvent.clear(input);
    await userEvent.type(input, next!);
    await click('Save ' + kind);
    expect(await screen.findByRole('alert')).toHaveTextContent('Change denied');
    expect(input).toHaveValue(next);
    await click('Cancel ' + kind);
    expect(screen.queryByLabelText(label!)).not.toBeInTheDocument();
    expect(client.changeTask).toHaveBeenCalledTimes(1);
  });

  it('requires a blocking reason and confirms cancellation separately', async () => {
    const client = withThread(taskThread({}, { canBlock: true, canCancel: true }));
    renderInspector(client, open);
    await click('Block task');
    await click('Confirm block');
    expect(client.changeTask).not.toHaveBeenCalled();
    await userEvent.type(screen.getByLabelText('Blocking reason'), 'Review');
    await click('Confirm block');
    expect(await screen.findByText('Task blocked.')).toBeVisible();
    expect(client.changeTask.mock.calls[0]![0].action).toEqual({ case: 'block', value: { reason: 'Review' } });
    await click('Cancel task');
    expect(client.changeTask).toHaveBeenCalledTimes(1);
    await click('Confirm cancellation');
    expect(await screen.findByText('Task canceled.')).toBeVisible();
    expect(client.changeTask.mock.calls[1]![0].action.case).toBe('cancel');
  });

  it('shows live run details only while the lease is active and displays the recorded decision', async () => {
    const task = taskThread(held());
    task.task!.liveRun = create(board.TaskLiveRunSchema, {
      checkout: 'branch',
      machine: 'builder',
      agent: 'worker',
      liveness: 'running',
      diff: 'diff-ref',
      result: 'result-ref',
    });
    task.task!.permission = create(board.TaskPermissionSchema, { responseCancelled: true, toolCall: 'edit' });
    const { unmount } = renderInspector(withThread(task), open);
    await screen.findByText('running');
    for (const value of ['branch', 'builder', 'worker', 'diff-ref', 'result-ref', 'Canceled for edit'])
      expect(screen.getByText(value)).toBeVisible();
    unmount();
    task.task!.lease!.expiresAtMs = 1n;
    renderInspector(withThread(task), open);
    expect(await screen.findByText('Recorded session only')).toBeVisible();
    expect(screen.queryByText('diff-ref')).not.toBeInTheDocument();
  });
});

it('retries a lost claim at the same duration and key and refreshes the lease', async () => {
  const client = withThread(taskThread({}, { canClaim: true }));
  client.changeTask.mockRejectedValueOnce(new Error('No receipt')).mockImplementationOnce(async () => {
    client.getThread.mockResolvedValue(taskThread(held(), { canManageLease: true }));
    return leaseReceipt();
  });
  renderInspector(client, open);
  await userEvent.click(await screen.findByText('Claim task'));
  expect(await screen.findByRole('alert')).toHaveTextContent('No receipt');
  expect(screen.getByText('Claim acknowledgement pending.')).toBeVisible();
  await userEvent.click(screen.getByText('Retry claim'));
  expect(await screen.findByText('Release task')).toBeVisible();
  expect(screen.getByText('Claimed in this tab.')).toBeVisible();
  expect(client.changeTask.mock.calls[0]![0].idempotencyKey).toBeTruthy();
  expect(client.changeTask.mock.calls[1]![0]).toEqual(client.changeTask.mock.calls[0]![0]);
});

describe('task leases held in this tab', () => {
  const click = async (name: string | RegExp) => userEvent.click(await screen.findByRole('button', { name }));

  // A tail that publishes one event each time the test calls `push`, so the panel refreshes.
  const pushes = () => {
    const waiting: Array<() => void> = [];
    let wake: (() => void) | undefined;
    return {
      push: () => {
        waiting.push(() => undefined);
        wake?.();
      },
      tail: async function* (_request: unknown, options?: { signal?: AbortSignal }) {
        while (!options?.signal?.aborted) {
          if (waiting.length === 0) await new Promise<void>((resolve) => (wake = resolve));
          waiting.shift();
          yield create(board.EventSchema, { kind: 'task.changed', threadId: 't-1' });
        }
      },
    };
  };

  it('treats a lease claimed in another tab as not held here', async () => {
    const client = withThread(taskThread(held(), { canManageLease: true, canComplete: true }));
    renderInspector(client, open);
    expect(await screen.findByText('Claimed in another tab.')).toBeVisible();
    for (const name of ['Renew lease', 'Release task', 'Complete task', 'Fail task'])
      expect(screen.queryByRole('button', { name })).toBeNull();
  });

  it('keeps the lease after Board refuses a renewal and offers a retry after a lost acknowledgement', async () => {
    claimedHere();
    const client = withThread(taskThread(held(), { canManageLease: true }));
    client.changeTask
      .mockRejectedValueOnce(new ConnectError('lease too long', Code.InvalidArgument))
      .mockRejectedValueOnce(new Error('No receipt'));
    renderInspector(client, open);
    await click('Renew lease');
    expect(await screen.findByRole('alert')).toHaveTextContent('lease too long');
    expect(await screen.findByRole('button', { name: 'Renew lease' })).toBeEnabled();
    expect(screen.getByText('Claimed in this tab.')).toBeVisible();
    await click('Renew lease');
    expect(await screen.findByRole('button', { name: 'Retry renew' })).toBeVisible();
    expect(client.changeTask.mock.calls[1]![0].idempotencyKey).not.toBe(
      client.changeTask.mock.calls[0]![0].idempotencyKey,
    );
  });

  it('rearms the expiry timer for a lease longer than the browser timeout limit', async () => {
    vi.useFakeTimers();
    try {
      const duration = 30 * 24 * 60 * 60 * 1000;
      const lease = create(board.LeaseSchema, {
        holder: viewer,
        epoch: 7n,
        expiresAtMs: BigInt(Date.now() + duration),
      });
      ensureLeaseRecord('brd-1', 't-1').lease = lease;
      renderInspector(withThread(taskThread(held({ lease }), { canManageLease: true, canClaim: true })), open);
      await act(() => vi.advanceTimersByTimeAsync(100));
      expect(screen.getByText('Renew lease')).toBeVisible();
      await act(() => vi.advanceTimersByTimeAsync(duration - 200));
      expect(screen.getByText('Renew lease')).toBeVisible();
      await act(() => vi.advanceTimersByTimeAsync(200));
      expect(screen.getByText('Lease expired.')).toBeVisible();
      expect(screen.queryByText('Renew lease')).toBeNull();
    } finally {
      vi.useRealTimers();
    }
  });

  it('rechecks the lease when it expires without a Board event', async () => {
    const expiresAtMs = BigInt(Date.now() + 5000);
    ensureLeaseRecord('brd-1', 't-1').lease = create(board.LeaseSchema, { holder: viewer, epoch: 7n, expiresAtMs });
    const client = withThread(
      taskThread(held({ lease: { holder: viewer, epoch: 7n, expiresAtMs } }), {
        canManageLease: true,
        canClaim: true,
      }),
    );
    renderInspector(client, open);
    expect(await screen.findByRole('button', { name: 'Renew lease' }, { timeout: 4000 })).toBeVisible();
    expect(await screen.findByText('Lease expired.', {}, { timeout: 8000 })).toBeVisible();
    expect(screen.queryByRole('button', { name: 'Renew lease' })).toBeNull();
    expect(screen.getByRole('button', { name: 'Claim task' })).toBeVisible();
    expect(await screen.findByText('Recorded session only')).toBeVisible();
  }, 20_000);

  it('hides an expired permission request without a Board event', async () => {
    const task = held({
      permission: create(board.TaskPermissionSchema, {
        requestId: 'req',
        epoch: 7n,
        session: 's-1',
        toolCall: 'edit',
        expiresAtMs: BigInt(Date.now() + 400),
        options: [{ optionId: 'allow', kind: 'allow_once', label: 'Allow' }],
      }),
    });
    const value = taskThread(task, { canAnswerPermission: true });
    value.task!.liveRun = create(board.TaskLiveRunSchema, { liveness: 'running' });
    renderInspector(withThread(value), open);
    expect(await screen.findByText('Waiting for permission')).toBeVisible();
    await waitFor(() => expect(screen.queryByRole('button', { name: /Allow once/ })).toBeNull(), { timeout: 3000 });
    expect(screen.getByText('running')).toBeVisible();
  });

  it('clears the verification for a new request and after lost access', async () => {
    const request = (requestId: string) =>
      create(board.TaskPermissionSchema, {
        requestId,
        epoch: 7n,
        session: 's-1',
        toolCall: 'edit',
        expiresAtMs: future(),
        options: [{ optionId: 'allow', kind: 'allow_once', label: 'Allow' }],
      });
    const { push, tail } = pushes();
    let current = taskThread(held({ permission: request('req-1') }), { canAnswerPermission: true });
    const client = withThread(current, { tail, getThread: vi.fn(async () => current) });
    renderInspector(client, open);
    const verify = await screen.findByLabelText(/independently verified/);
    await userEvent.click(verify);
    expect(verify).toBeChecked();

    current = taskThread(held({ permission: request('req-2') }), { canAnswerPermission: true });
    push();
    await waitFor(() => expect(screen.getByLabelText(/independently verified/)).not.toBeChecked());
    await userEvent.click(screen.getByLabelText(/independently verified/));

    current = taskThread(held({ permission: request('req-2') }), {});
    push();
    await waitFor(() => expect(screen.getByLabelText(/independently verified/)).toBeDisabled());
    current = taskThread(held({ permission: request('req-2') }), { canAnswerPermission: true });
    push();
    await waitFor(() => expect(screen.getByLabelText(/independently verified/)).toBeEnabled());
    expect(screen.getByLabelText(/independently verified/)).not.toBeChecked();
    expect(screen.getByRole('button', { name: /Allow once/ })).toBeDisabled();
  });

  it.each(['access revoked', 'lease released', 'lease expired', 'epoch changed'])(
    'keeps an unsent failure reason and blocks submission after %s',
    async (change) => {
      claimedHere();
      const { push, tail } = pushes();
      const access = { canManageLease: true };
      let current = taskThread(held(), access);
      const client = withThread(current, { tail, getThread: vi.fn(async () => current) });
      renderInspector(client, open);
      await click('Fail task');
      await userEvent.type(screen.getByLabelText('Failure reason'), 'Build failed');
      if (change === 'access revoked') current = taskThread(held());
      if (change === 'lease released') current = taskThread({}, access);
      if (change === 'lease expired')
        current = taskThread(held({ lease: { holder: viewer, epoch: 7n, expiresAtMs: 1n } }), access);
      if (change === 'epoch changed') {
        claimedHere(8n);
        current = taskThread(held({ lease: { holder: viewer, epoch: 8n, expiresAtMs: future() } }), access);
      }
      push();
      expect(await screen.findByText(/This status change is unavailable/)).toBeVisible();
      expect(screen.getByLabelText('Failure reason')).toHaveValue('Build failed');
      expect(screen.getByRole('button', { name: 'Confirm failure' })).toBeDisabled();
      await click('Dismiss');
      expect(screen.queryByLabelText('Failure reason')).toBeNull();
      expect(client.changeTask).not.toHaveBeenCalled();
    },
  );

  it.each(['access revoked', 'epoch changed'])('rejects a frozen retry after %s', async (change) => {
    claimedHere();
    const access = { canManageLease: true };
    let current = taskThread(held(), access);
    const changeTask = vi.fn(async () => {
      if (change === 'access revoked') current = taskThread(held());
      else {
        claimedHere(8n);
        current = taskThread(held({ lease: { holder: viewer, epoch: 8n, expiresAtMs: future() } }), access);
      }
      throw new Error('Lost acknowledgement');
    });
    renderInspector(withThread(current, { getThread: vi.fn(async () => current), changeTask }), open);
    await click('Fail task');
    await userEvent.type(screen.getByLabelText('Failure reason'), 'Build failed');
    await click('Confirm failure');
    expect(await screen.findByRole('alert')).toHaveTextContent('Lost acknowledgement');
    await screen.findByText(/This status change is unavailable/);
    const retry = await screen.findByRole('button', { name: 'Retry failure' });
    fireEvent.submit(screen.getByRole('form', { name: 'Confirm task status' }));
    expect(changeTask).toHaveBeenCalledTimes(1);
    expect(retry).toBeDisabled();
    expect(screen.getByLabelText('Failure reason')).toHaveValue('Build failed');
    await click('Dismiss');
    expect(screen.queryByLabelText('Failure reason')).toBeNull();
  });

  it('keeps other status controls when the lease expires just before an immediate action', async () => {
    claimedHere();
    const client = withThread(taskThread(held(), { canComplete: true, canCancel: true }));
    renderInspector(client, open);
    const complete = await screen.findByRole('button', { name: 'Complete task' });
    const expired = Date.now() + 700_000;
    const clock = vi.spyOn(Date, 'now').mockReturnValue(expired);
    try {
      fireEvent.click(complete);
      expect(client.changeTask).not.toHaveBeenCalled();
      expect(screen.getByRole('button', { name: 'Cancel task' })).toBeEnabled();
    } finally {
      clock.mockRestore();
    }
  });

  it('checks the clock again when retrying before the lease timer renders', async () => {
    claimedHere();
    const changeTask = vi.fn().mockRejectedValueOnce(new Error('Lost acknowledgement'));
    renderInspector(withThread(taskThread(held(), { canComplete: true }), { changeTask }), open);
    await click('Complete task');
    const retry = await screen.findByRole('button', { name: 'Retry completion' });
    await waitFor(() => expect(retry).toBeEnabled());
    const expired = Date.now() + 700_000;
    const clock = vi.spyOn(Date, 'now').mockReturnValue(expired);
    try {
      fireEvent.click(retry);
      expect(changeTask).toHaveBeenCalledTimes(1);
      expect(retry).toBeDisabled();
    } finally {
      clock.mockRestore();
    }
  });

  it('disables a status choice once the action is no longer available', async () => {
    const { push, tail } = pushes();
    let current = taskThread({}, { canCancel: true });
    const client = withThread(current, { tail, getThread: vi.fn(async () => current) });
    renderInspector(client, open);
    await click('Cancel task');
    expect(screen.getByRole('button', { name: 'Confirm cancellation' })).toBeVisible();
    current = taskThread({}, {});
    push();
    await waitFor(() => expect(screen.getByRole('button', { name: 'Confirm cancellation' })).toBeDisabled());
    expect(client.changeTask).not.toHaveBeenCalled();
  });

  it('keeps task edit drafts per thread across thread switches and access changes', async () => {
    const { push, tail } = pushes();
    const access = { canAssign: true };
    let first = taskThread({ assignee: 'bob' }, access);
    const second = thread('t-2', [message('m-2', 'Other work')], {
      task: create(board.TaskSchema, { state: 'ready', assignee: 'dave' }),
      taskAccess: create(board.TaskLeaseAccessSchema, access),
    });
    const client = withThread(first, {
      tail,
      listThreads: vi.fn(async () =>
        create(board.ListThreadsResponseSchema, {
          threads: [
            create(board.ThreadSummarySchema, { threadId: 't-1', channel: 'general', root: message('m-1', 'Do it') }),
            create(board.ThreadSummarySchema, {
              threadId: 't-2',
              channel: 'general',
              root: message('m-2', 'Other work'),
            }),
          ],
        }),
      ),
      getThread: vi.fn(async ({ threadId }: { threadId: string }) => (threadId === 't-2' ? second : first)),
    });
    renderInspector(client, open);
    await click('Change assignment');
    const field = screen.getByLabelText('Assignee actor ID');
    await userEvent.clear(field);
    await userEvent.type(field, 'carol');

    await userEvent.click(await screen.findByRole('button', { name: /Other work/ }));
    expect(await screen.findByText('dave')).toBeVisible();
    expect(screen.queryByLabelText('Assignee actor ID')).toBeNull();
    await userEvent.click(screen.getByRole('button', { name: /Do it/ }));
    expect(await screen.findByLabelText('Assignee actor ID')).toHaveValue('carol');

    first = taskThread({ assignee: 'bob' }, {});
    push();
    await waitFor(() => expect(screen.queryByLabelText('Assignee actor ID')).toBeNull());
    first = taskThread({ assignee: 'bob' }, access);
    push();
    expect(await screen.findByLabelText('Assignee actor ID')).toHaveValue('carol');
    expect(client.changeTask).not.toHaveBeenCalled();
  });

  it('links only HTTPS run references and opens them without a referrer', async () => {
    const value = taskThread(held());
    value.task!.liveRun = create(board.TaskLiveRunSchema, {
      liveness: 'running',
      terminal: 'https://runs.example/terminal/1',
      diff: 'http://runs.example/diff',
      result: 'data:text/plain,done',
    });
    renderInspector(withThread(value), open);
    const link = await screen.findByRole('link', { name: 'https://runs.example/terminal/1' });
    expect(link).toHaveAttribute('href', 'https://runs.example/terminal/1');
    expect(link).toHaveAttribute('rel', 'noopener noreferrer');
    expect(link).toHaveAttribute('target', '_blank');
    expect(screen.getByText('http://runs.example/diff')).not.toHaveAttribute('href');
    expect(screen.getByText('data:text/plain,done')).toBeVisible();
    expect(screen.getAllByRole('link')).toHaveLength(1);
  });
});
