import { create } from '@bufbuild/protobuf';
import { act, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { board } from '@trogonai/proto';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { resetPageLifecycle } from './page-lifecycle';
import { boardInfo, fakeClient, idleTail, message, renderInspector, thread } from './test-support';

const summary = (threadId: string, text: string, channel = 'general') =>
  create(board.ThreadSummarySchema, { threadId, channel, messageCount: 1n, root: message(`m-${threadId}`, text) });

const localTime = (at: number) => new Date(at - new Date(at).getTimezoneOffset() * 60_000).toISOString().slice(0, 16);

beforeEach(() => {
  localStorage.clear();
  resetPageLifecycle();
});

afterEach(() => vi.restoreAllMocks());

describe('restoring the destination', () => {
  it('waits for the board, then selects the first readable channel in place of a missing one', async () => {
    let loaded!: () => void;
    const ready = new Promise<void>((resolve) => {
      loaded = resolve;
    });
    const getBoard = vi.fn(async () => {
      await ready;
      return boardInfo();
    });
    const { replaced } = renderInspector(fakeClient({ getBoard }), { channel: 'retired' });
    await waitFor(() => expect(getBoard).toHaveBeenCalled());
    expect(screen.queryByRole('form', { name: 'New message' })).toBeNull();
    loaded();
    const form = within(await screen.findByRole('form', { name: 'New message' }));
    expect(replaced).toEqual([{ channel: 'general' }]);
    expect(form.getByLabelText('Channel')).toHaveValue('general');
  });

  it('keeps a readable requested channel without rewriting the address', async () => {
    const { replaced } = renderInspector(fakeClient(), { channel: 'random' });
    const form = within(await screen.findByRole('form', { name: 'New message' }));
    expect(form.getByLabelText('Channel')).toHaveValue('random');
    expect(replaced).toEqual([]);
  });

  it('selects the channel of a linked thread and focuses the linked message', async () => {
    const getThread = vi.fn(async () =>
      thread('t-9', [message('m-1', 'First'), message('m-2', 'Linked')], { channel: 'random' }),
    );
    const { replaced } = renderInspector(fakeClient({ getThread }), {
      channel: 'general',
      thread: 't-9',
      message: 'm-2',
    });
    const form = within(await screen.findByRole('form', { name: 'New message' }));
    expect(replaced).toEqual([{ channel: 'random', thread: 't-9', message: 'm-2' }]);
    expect(form.getByLabelText('Channel')).toHaveValue('random');
    await waitFor(() => expect(document.querySelector('[data-message="m-2"]')).toHaveFocus());
  });
});

describe('reply drafts', () => {
  it('starts a fresh reply when another thread opens', async () => {
    const listThreads = vi.fn(async () =>
      create(board.ListThreadsResponseSchema, {
        threads: [summary('t-1', 'First topic'), summary('t-2', 'Second topic')],
      }),
    );
    const getThread = vi.fn(async ({ threadId }: { threadId: string }) =>
      thread(threadId, [message(`body-${threadId}`, `Body ${threadId}`)]),
    );
    renderInspector(fakeClient({ listThreads, getThread }), { channel: 'general', thread: 't-1' });
    expect(await screen.findByText('Body t-1')).toBeVisible();
    await userEvent.type(within(screen.getByRole('form', { name: 'Reply' })).getByLabelText('Reply'), 'Half done');
    await userEvent.click(await screen.findByText('Second topic'));
    expect(await screen.findByText('Body t-2')).toBeVisible();
    expect(within(screen.getByRole('form', { name: 'Reply' })).getByLabelText('Reply')).toHaveValue('');
  });
});

describe('the Tasks view composer', () => {
  it('only creates tasks and starts in the task channel filter', async () => {
    const changeTask = vi.fn(async (..._args: any[]) => create(board.WriteResponseSchema, { threadId: 't-task' }));
    renderInspector(fakeClient({ changeTask }), { channel: 'general', view: 'tasks', taskChannel: 'ops' });
    const form = within(await screen.findByRole('form', { name: 'New task' }));
    expect(form.queryByLabelText('Create as task')).toBeNull();
    expect(form.queryByLabelText('Post delivery')).toBeNull();
    expect(form.getByLabelText('Channel')).toHaveValue('ops');
    await userEvent.click(form.getByRole('button', { name: 'Create task' }));
    expect(await form.findByRole('alert')).toHaveTextContent('Enter a channel and task description.');
    await userEvent.type(form.getByLabelText('Task description'), 'Rotate keys');
    await userEvent.click(form.getByRole('button', { name: 'Create task' }));
    expect(await screen.findByText('Task created.')).toBeVisible();
    expect(changeTask.mock.calls[0]![0].action).toMatchObject({
      case: 'create',
      value: { post: { channel: 'ops', content: { markdown: 'Rotate keys' } } },
    });
    expect(within(screen.getByRole('form', { name: 'New task' })).getByLabelText('Task description')).toHaveValue('');
  });

  it('keeps the channel of a draft or of a channel prefix filter', async () => {
    renderInspector(fakeClient(), { channel: 'general', taskChannel: 'ops' });
    const draft = within(await screen.findByRole('form', { name: 'New message' }));
    await userEvent.type(draft.getByLabelText('Message'), 'Draft');
    await userEvent.click(screen.getByRole('button', { name: 'Tasks' }));
    const form = within(await screen.findByRole('form', { name: 'New task' }));
    expect(form.getByLabelText('Channel')).toHaveValue('general');
    expect(form.getByLabelText('Task description')).toHaveValue('Draft');
  });

  it('ignores a channel prefix filter', async () => {
    renderInspector(fakeClient(), { channel: 'general', view: 'tasks', taskChannel: 'ops/' });
    const form = within(await screen.findByRole('form', { name: 'New task' }));
    expect(form.getByLabelText('Channel')).toHaveValue('general');
  });

  it('returns to a message after creating a task from the thread view', async () => {
    const changeTask = vi.fn(async (..._args: any[]) => create(board.WriteResponseSchema, { threadId: 't-task' }));
    renderInspector(fakeClient({ changeTask }), { channel: 'general' });
    const form = within(await screen.findByRole('form', { name: 'New message' }));
    await userEvent.click(form.getByLabelText('Create as task'));
    await userEvent.type(form.getByLabelText('Task description'), 'Ship it');
    await userEvent.click(form.getByRole('button', { name: 'Create task' }));
    expect(await screen.findByText('Task created.')).toBeVisible();
    const next = within(screen.getByRole('form', { name: 'New message' }));
    expect(next.getByLabelText('Create as task')).not.toBeChecked();
    expect(next.getByLabelText('Post delivery')).toBeInTheDocument();
  });

  it('rejects a label key given twice', async () => {
    const writeMessage = vi.fn();
    renderInspector(fakeClient({ writeMessage }), { channel: 'general' });
    const form = within(await screen.findByRole('form', { name: 'New message' }));
    await userEvent.type(form.getByLabelText('Message'), 'Hello');
    await userEvent.type(form.getByLabelText('Post labels'), 'kind=a{enter}kind=b');
    await userEvent.click(form.getByRole('button', { name: 'Post message' }));
    expect(await form.findByRole('alert')).toHaveTextContent('A label key can only appear once.');
    expect(writeMessage).not.toHaveBeenCalled();
  });
});

describe('scheduling retries', () => {
  it('reuses the schedule ID and exact payload after a lost acknowledgement before the send time', async () => {
    const createSchedule = vi
      .fn()
      .mockRejectedValueOnce(new Error('No acknowledgement'))
      .mockResolvedValue(create(board.ScheduleSchema, {}));
    renderInspector(fakeClient({ createSchedule }), { channel: 'general' });
    const form = within(await screen.findByRole('form', { name: 'New message' }));
    await userEvent.type(form.getByLabelText('Message'), 'Later');
    await userEvent.selectOptions(form.getByLabelText('Post delivery'), 'once');
    await userEvent.type(form.getByLabelText('Send at'), localTime(Date.now() + 3_600_000));
    await userEvent.click(form.getByRole('button', { name: 'Schedule message' }));
    expect(await form.findByRole('alert')).toHaveTextContent('No acknowledgement');

    await userEvent.click(form.getByRole('button', { name: 'Schedule message' }));
    expect(await screen.findByText('Message scheduled.')).toBeVisible();
    const [first, retry] = createSchedule.mock.calls.map(([request]) => request as board.CreateScheduleRequest);
    expect(retry!.scheduleId).toBe(first!.scheduleId);
    expect(retry!.spec).toEqual(first!.spec);
  });

  it('never creates an elapsed schedule when the original request did not arrive', async () => {
    const createSchedule = vi.fn().mockRejectedValue(new Error('No acknowledgement'));
    const getSchedule = vi.fn().mockRejectedValue(new Error('Schedule not found'));
    renderInspector(fakeClient({ createSchedule, getSchedule }), { channel: 'general' });
    const form = within(await screen.findByRole('form', { name: 'New message' }));
    await userEvent.type(form.getByLabelText('Message'), 'Later');
    await userEvent.selectOptions(form.getByLabelText('Post delivery'), 'once');
    await userEvent.type(form.getByLabelText('Send at'), localTime(Date.now() + 3_600_000));
    await userEvent.click(form.getByRole('button', { name: 'Schedule message' }));
    expect(await form.findByRole('alert')).toHaveTextContent('No acknowledgement');
    const now = Date.now.bind(Date);
    vi.spyOn(Date, 'now').mockImplementation(() => now() + 7_200_000);
    await userEvent.click(form.getByRole('button', { name: 'Schedule message' }));
    expect(await form.findByRole('alert')).toHaveTextContent('Schedule not found');
    const { scheduleId, spec } = createSchedule.mock.calls[0]![0] as board.CreateScheduleRequest;
    getSchedule.mockResolvedValueOnce(
      create(board.ScheduleSchema, {
        id: scheduleId,
        state: board.Schedule_State.PENDING,
        spec: { firstAtMs: spec!.firstAtMs, target: spec!.target, content: { markdown: 'Different message' } },
      }),
    );
    await userEvent.click(form.getByRole('button', { name: 'Schedule message' }));
    expect(await form.findByRole('alert')).toHaveTextContent('Could not confirm the original schedule');
    expect(createSchedule).toHaveBeenCalledTimes(1);
    expect(form.getByLabelText('Message')).toHaveValue('Later');
  });

  it('keeps the draft when another tab canceled the schedule before retry', async () => {
    const createSchedule = vi
      .fn()
      .mockRejectedValueOnce(new Error('No acknowledgement'))
      .mockResolvedValue(create(board.ScheduleSchema, { state: board.Schedule_State.CANCELED }));
    renderInspector(fakeClient({ createSchedule }), { channel: 'general' });
    const form = within(await screen.findByRole('form', { name: 'New message' }));
    await userEvent.type(form.getByLabelText('Message'), 'Later');
    await userEvent.selectOptions(form.getByLabelText('Post delivery'), 'once');
    await userEvent.type(form.getByLabelText('Send at'), localTime(Date.now() + 3_600_000));
    await userEvent.click(form.getByRole('button', { name: 'Schedule message' }));
    expect(await form.findByRole('alert')).toHaveTextContent('No acknowledgement');
    await userEvent.click(form.getByRole('button', { name: 'Schedule message' }));
    expect(await form.findByRole('alert')).toHaveTextContent('Schedule was canceled');
    expect(form.getByLabelText('Message')).toHaveValue('Later');
    expect(screen.queryByText('Message scheduled.')).toBeNull();
  });

  it('refuses a changed draft once the time passed and uses a new ID for the next schedule', async () => {
    const createSchedule = vi
      .fn()
      .mockRejectedValueOnce(new Error('No acknowledgement'))
      .mockResolvedValue(create(board.ScheduleSchema, {}));
    renderInspector(fakeClient({ createSchedule }), { channel: 'general' });
    const form = within(await screen.findByRole('form', { name: 'New message' }));
    await userEvent.type(form.getByLabelText('Message'), 'Later');
    await userEvent.selectOptions(form.getByLabelText('Post delivery'), 'once');
    const sendAt = form.getByLabelText('Send at');
    await userEvent.type(sendAt, localTime(Date.now() + 3_600_000));
    await userEvent.click(form.getByRole('button', { name: 'Schedule message' }));
    expect(await form.findByRole('alert')).toHaveTextContent('No acknowledgement');

    const now = Date.now.bind(Date);
    const clock = vi.spyOn(Date, 'now').mockImplementation(() => now() + 7_200_000);
    await userEvent.type(form.getByLabelText('Message'), ' edited');
    await userEvent.click(form.getByRole('button', { name: 'Schedule message' }));
    expect(await form.findByRole('alert')).toHaveTextContent('Choose a future send time.');
    expect(createSchedule).toHaveBeenCalledTimes(1);

    clock.mockRestore();
    await userEvent.click(form.getByRole('button', { name: 'Schedule message' }));
    expect(await screen.findByText('Message scheduled.')).toBeVisible();
    const [first, second] = createSchedule.mock.calls.map(([request]) => request as board.CreateScheduleRequest);
    expect(second!.scheduleId).not.toBe(first!.scheduleId);

    await userEvent.type(form.getByLabelText('Message'), 'Another');
    await userEvent.selectOptions(form.getByLabelText('Post delivery'), 'once');
    await userEvent.type(form.getByLabelText('Send at'), localTime(Date.now() + 3_600_000));
    await userEvent.click(form.getByRole('button', { name: 'Schedule message' }));
    await waitFor(() => expect(createSchedule).toHaveBeenCalledTimes(3));
    const third = createSchedule.mock.calls[2]![0] as board.CreateScheduleRequest;
    expect(third.scheduleId).not.toBe(second!.scheduleId);
  });
});

describe('the schedules list', () => {
  const schedule = (id: string, state: board.Schedule_State, text: string) =>
    create(board.ScheduleSchema, {
      id,
      state,
      channel: 'general',
      dueAtMs: 4_000_000_000_000n,
      spec: { firstAtMs: 1n, target: { case: 'threadId', value: 't-1' }, content: { markdown: text } },
    });

  it('offers cancellation only for pending schedules and empties itself when a refresh fails', async () => {
    const listSchedules = vi
      .fn()
      .mockResolvedValueOnce({
        schedules: [
          schedule('s-1', board.Schedule_State.PENDING, 'Waiting'),
          schedule('s-2', board.Schedule_State.DELIVERING, 'Sending'),
        ],
      })
      .mockRejectedValue(new Error('Unavailable'));
    renderInspector(fakeClient({ listSchedules }));
    const panel = within(await screen.findByRole('region', { name: 'Scheduled messages' }));
    expect(await panel.findByText('Sending')).toBeVisible();
    expect(panel.getAllByText('Reply in general')).toHaveLength(2);
    expect(
      panel.getAllByRole('button', { name: /^Cancel schedule/ }).map((button) => button.getAttribute('aria-label')),
    ).toEqual(['Cancel schedule Waiting']);
    await userEvent.click(panel.getByText('Refresh schedules'));
    expect(await panel.findByText('Scheduled messages unavailable.')).toBeVisible();
    expect(panel.queryByText('Waiting')).toBeNull();
  });
});

describe('page lifecycle', () => {
  it('closes the live feed when the page is hidden and reopens it when the page is shown again', async () => {
    const signals: AbortSignal[] = [];
    const tail = vi.fn((request: unknown, options?: { signal?: AbortSignal }) => {
      signals.push(options!.signal!);
      return idleTail(request, options);
    });
    renderInspector(fakeClient({ tail }), { channel: 'general' });
    await waitFor(() => expect(tail).toHaveBeenCalledTimes(1));
    act(() => {
      window.dispatchEvent(new Event('pagehide'));
    });
    await waitFor(() => expect(signals[0]!.aborted).toBe(true));
    expect(tail).toHaveBeenCalledTimes(1);
    act(() => {
      window.dispatchEvent(Object.assign(new Event('pageshow'), { persisted: true }));
    });
    await waitFor(() => expect(tail).toHaveBeenCalledTimes(2));
    expect(signals[1]!.aborted).toBe(false);
  });
});

describe('message editors through live refreshes', () => {
  function liveThread() {
    let publish!: () => void;
    const change = new Promise<void>((resolve) => {
      publish = resolve;
    });
    let current = message('m-1', 'Original', { revision: 3n, labels: { stage: 'ready' } });
    let served = 0n;
    const client = {
      getThread: async () => {
        served = current.revision;
        return thread('t-1', [current]);
      },
      tail: async function* () {
        await change;
        current = message('m-1', 'Changed elsewhere', { revision: 4n, labels: { stage: 'done' } });
        yield create(board.EventSchema, { kind: 'message.edited', channel: 'general', threadId: 't-1' });
        await new Promise(() => {});
      },
    };
    return { client, refresh: publish, served: () => served };
  }

  it('keeps the revision the editor opened with and reuses the write key on a retry', async () => {
    const writeMessage = vi
      .fn()
      .mockRejectedValueOnce(new Error('No acknowledgement'))
      .mockResolvedValue(create(board.WriteResponseSchema, { threadId: 't-1' }));
    const live = liveThread();
    renderInspector(fakeClient({ ...live.client, writeMessage }), { channel: 'general', thread: 't-1' });
    await userEvent.click(await screen.findByRole('button', { name: 'Edit message' }));
    live.refresh();
    await waitFor(() => expect(live.served()).toBe(4n));
    await act(async () => {});
    const editor = screen.getByRole('textbox', { name: 'Edit message' });
    await userEvent.clear(editor);
    await userEvent.type(editor, 'Mine');
    await userEvent.click(screen.getByRole('button', { name: 'Save edit' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('No acknowledgement');
    expect(editor).toHaveValue('Mine');
    await userEvent.click(screen.getByRole('button', { name: 'Save edit' }));
    await waitFor(() => expect(writeMessage).toHaveBeenCalledTimes(2));
    const [first, retry] = writeMessage.mock.calls.map(([request]) => request as board.WriteMessageRequest);
    expect(first!.action).toMatchObject({ case: 'edit', value: { ifRevision: 3n, content: { markdown: 'Mine' } } });
    expect(retry).toEqual(first);
  });

  it('conditions a label change on the value the editor opened with', async () => {
    const writeMessage = vi.fn(async (..._args: any[]) => create(board.WriteResponseSchema, { threadId: 't-1' }));
    const live = liveThread();
    renderInspector(fakeClient({ ...live.client, writeMessage }), { channel: 'general', thread: 't-1' });
    await userEvent.click(await screen.findByRole('button', { name: 'Edit label stage' }));
    live.refresh();
    expect(await screen.findByText('Changed elsewhere')).toBeVisible();
    const value = screen.getByLabelText('Label value');
    await userEvent.clear(value);
    await userEvent.type(value, 'shipping');
    await userEvent.click(screen.getByRole('button', { name: 'Save label' }));
    await waitFor(() => expect(writeMessage).toHaveBeenCalledTimes(1));
    expect((writeMessage.mock.calls[0]![0] as board.WriteMessageRequest).action.value).toMatchObject({
      changes: [{ key: 'stage', value: 'shipping', condition: { case: 'equals', value: 'ready' } }],
    });
  });

  it('deletes with the opened revision and reuses the write key on a retry', async () => {
    const writeMessage = vi
      .fn()
      .mockRejectedValueOnce(new Error('No acknowledgement'))
      .mockResolvedValue(create(board.WriteResponseSchema, { threadId: 't-1' }));
    const live = liveThread();
    renderInspector(fakeClient({ ...live.client, writeMessage }), { channel: 'general', thread: 't-1' });
    await userEvent.click(await screen.findByRole('button', { name: 'Delete message' }));
    live.refresh();
    expect(await screen.findByText('Changed elsewhere')).toBeVisible();
    await userEvent.click(screen.getByRole('button', { name: 'Confirm delete' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('No acknowledgement');
    await userEvent.click(screen.getByRole('button', { name: 'Confirm delete' }));
    await waitFor(() => expect(writeMessage).toHaveBeenCalledTimes(2));
    const [first, retry] = writeMessage.mock.calls.map(([request]) => request as board.WriteMessageRequest);
    expect(first!.action).toMatchObject({ case: 'delete', value: { messageId: 'm-1', ifRevision: 3n } });
    expect(retry).toEqual(first);
  });
});
