import { create, type MessageInitShape } from '@bufbuild/protobuf';
import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { board } from '@trogonai/proto';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { fakeClient, message, renderInspector, thread, viewer } from './test-support';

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

beforeEach(() => localStorage.clear());

describe('task panel', () => {
  it('shows task details', async () => {
    const client = withThread(taskThread({ assignee: 'bob', needs: ['t-0'] }));
    renderInspector(client, open);
    const panel = await screen.findByRole('region', { name: /task/i });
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
    const client = withThread(taskThread(held(), { canManageLease: true }));
    renderInspector(client, open);
    expect(await screen.findByText(/You hold the lease/)).toBeInTheDocument();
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
    const client = withThread(taskThread(held(), { canComplete: true, canCancel: true, canBlock: true }));
    renderInspector(client, open);
    const section = await screen.findByRole('region', { name: 'Task status actions' });
    expect(within(section).getByRole('button', { name: 'Complete task' })).toBeInTheDocument();
    expect(within(section).queryByRole('button', { name: 'Fail task' })).toBeNull();
    expect(within(section).queryByRole('button', { name: 'Reopen task' })).toBeNull();
  });

  it('completes immediately with the lease epoch', async () => {
    const client = withThread(taskThread(held(), { canComplete: true }));
    renderInspector(client, open);
    await userEvent.click(await screen.findByRole('button', { name: 'Complete task' }));
    await waitFor(() => expect(client.changeTask).toHaveBeenCalledTimes(1));
    expect(client.changeTask.mock.calls[0]![0].action).toMatchObject({ case: 'complete', value: { epoch: 7n } });
  });

  it('requires a reason to fail a task, then sends it', async () => {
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
    await screen.findByRole('region', { name: /task/i });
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
    renderInspector(withThread(running()), open);
    expect(await screen.findByRole('button', { name: 'View terminal' })).toBeInTheDocument();
  });

  for (const [name, status] of [
    ['in direct sign-in, which forwards Board calls but cannot open the terminal yet', { terminal: false }],
    ['when the status does not report the terminal', {}],
  ] as const) {
    it(`hides the terminal ${name}`, async () => {
      const fetch = serveStatus({ state: 'ready', credentials: 'server', ...status });
      renderInspector(withThread(running()), open);
      await screen.findByRole('region', { name: /task/i });
      await waitFor(() => expect(fetch).toHaveBeenCalled());
      expect(screen.queryByRole('region', { name: 'Sandbox terminal' })).toBeNull();
      expect(screen.queryByRole('button', { name: 'View terminal' })).toBeNull();
    });
  }
});
