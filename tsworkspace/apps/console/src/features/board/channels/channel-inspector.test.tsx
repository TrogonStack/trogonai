import { create } from '@bufbuild/protobuf';
import { focusManager } from '@tanstack/react-query';
import { render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { board } from '@trogonai/proto';
import { beforeEach, describe, expect, it, vi } from 'vitest';

import { ChannelInspector } from './channel-inspector';
import { boardInfo, fakeClient, message, Providers, renderInspector, thread, viewer } from './test-support';

const seenKey = (actor = viewer) => `board.inspector.seen:${JSON.stringify(['brd-1', actor])}`;

const summary = (threadId: string, text: string, channel = 'general') =>
  create(board.ThreadSummarySchema, { threadId, channel, messageCount: 2n, root: message(`m-${threadId}`, text) });

beforeEach(() => localStorage.clear());

describe('channel list', () => {
  it('asks for notification permission only after opt-in and hides the offer after a decision', async () => {
    const requestPermission = vi.fn().mockResolvedValue('granted');
    vi.stubGlobal('Notification', { permission: 'default', requestPermission });
    try {
      renderInspector(fakeClient());
      const offer = await screen.findByRole('button', { name: 'Enable mention notifications' });
      expect(requestPermission).not.toHaveBeenCalled();
      await userEvent.click(offer);
      expect(requestPermission).toHaveBeenCalledOnce();
      await waitFor(() => expect(offer).not.toBeInTheDocument());
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it('lists channels and marks unread activity until the channel is read', async () => {
    localStorage.setItem(seenKey(), JSON.stringify({ general: '3' }));
    const client = fakeClient();
    const { changes } = renderInspector(client, { channel: 'random', view: 'activity' });
    const general = await screen.findByRole('button', { name: /^general/ });
    expect(within(general).getByTestId('unread')).toBeInTheDocument();
    expect(within(screen.getByRole('button', { name: /^random/ })).getByTestId('unread')).toBeInTheDocument();
    expect(client.getBoard).toHaveBeenCalledWith({ boardId: 'brd-1', includeActivity: true }, expect.anything());
    expect(changes).toEqual([]);
    await userEvent.click(general);
    await waitFor(() =>
      expect(within(screen.getByRole('button', { name: /^general/ })).queryByTestId('unread')).toBeNull(),
    );
    expect(within(screen.getByRole('button', { name: /^random/ })).getByTestId('unread')).toBeInTheDocument();
    expect(JSON.parse(localStorage.getItem(seenKey())!)).toEqual({ general: '5' });
  });

  it('counts existing activity as read on a first visit', async () => {
    renderInspector(fakeClient({ getBoard: async () => boardInfo({ viewerActor: 'bob' }) }), { view: 'activity' });
    await screen.findByRole('button', { name: /^random/ });
    await waitFor(() =>
      expect(JSON.parse(localStorage.getItem(seenKey('bob'))!)).toEqual({ general: '5', random: '1' }),
    );
    expect(screen.queryByTestId('unread')).toBeNull();
  });

  it('retains all initial positions when storage writes fail on the selected channel', async () => {
    const save = vi.spyOn(Storage.prototype, 'setItem').mockImplementation(() => {
      throw new Error('Storage unavailable');
    });
    try {
      renderInspector(fakeClient(), { channel: 'general' });
      await screen.findByRole('button', { name: 'random' });
      await waitFor(() => expect(save).toHaveBeenCalled());
      expect(screen.queryByTestId('unread')).toBeNull();
    } finally {
      save.mockRestore();
    }
  });

  it.each(['board', 'viewer'])('keeps reads separate when the %s changes without unmounting', async (change) => {
    const nextBoard = change === 'board' ? 'brd-2' : 'brd-1';
    const nextViewer = change === 'viewer' ? 'bob' : viewer;
    const nextKey = `board.inspector.seen:${JSON.stringify([nextBoard, nextViewer])}`;
    localStorage.setItem(nextKey, JSON.stringify({ general: '0', random: '0' }));
    const client = fakeClient();
    const inspector = (boardId: string) => (
      <Providers client={client}>
        <ChannelInspector boardId={boardId} search={{ channel: 'general' }} onSearch={() => {}} />
      </Providers>
    );
    const { rerender } = render(inspector('brd-1'));
    await waitFor(() => expect(JSON.parse(localStorage.getItem(seenKey())!)).toEqual({ general: '5', random: '1' }));
    client.getBoard.mockResolvedValue(
      boardInfo({ id: nextBoard, viewerActor: nextViewer, channelActivity: { general: 6n, random: 1n } }),
    );
    try {
      if (change === 'board') rerender(inspector(nextBoard));
      else {
        focusManager.setFocused(false);
        focusManager.setFocused(true);
      }
      await waitFor(() => expect(JSON.parse(localStorage.getItem(nextKey)!)).toEqual({ general: '6', random: '0' }));
      expect(screen.getByRole('button', { name: 'random' })).toHaveAttribute('aria-description', 'Unread activity');
    } finally {
      focusManager.setFocused(undefined);
    }
  });

  it('merges newer reads from another tab and never moves a read back', async () => {
    localStorage.setItem(seenKey(), JSON.stringify({ general: '2', random: '0' }));
    renderInspector(fakeClient(), { view: 'activity' });
    const random = await screen.findByRole('button', { name: /^random/ });
    expect(within(random).getByTestId('unread')).toBeInTheDocument();
    const other = { general: '5', random: '1' };
    localStorage.setItem(seenKey(), JSON.stringify(other));
    window.dispatchEvent(new StorageEvent('storage', { key: seenKey(), newValue: JSON.stringify(other) }));
    await waitFor(() => expect(screen.queryByTestId('unread')).toBeNull());
    const older = { general: '1', random: '0' };
    localStorage.setItem(seenKey(), JSON.stringify(older));
    window.dispatchEvent(new StorageEvent('storage', { key: seenKey(), newValue: JSON.stringify(older) }));
    await userEvent.click(screen.getByRole('button', { name: 'Tasks' }));
    expect(screen.queryByTestId('unread')).toBeNull();
  });

  it('shows an empty state without channels', async () => {
    renderInspector(
      fakeClient({ getBoard: vi.fn(async (..._args: any[]) => boardInfo({ channels: [], channelActivity: {} })) }),
    );
    expect(await screen.findByText('No channels yet.')).toBeInTheDocument();
  });

  it('shows a board failure', async () => {
    renderInspector(
      fakeClient({
        getBoard: vi.fn(async (..._args: any[]) => {
          throw new Error('denied');
        }),
      }),
    );
    expect(await screen.findByRole('alert')).toHaveTextContent('denied');
  });
});

describe('threads', () => {
  it('lists the threads of a channel and opens one', async () => {
    const client = fakeClient({
      listThreads: vi.fn(async (..._args: any[]) =>
        create(board.ListThreadsResponseSchema, {
          threads: [summary('t-1', 'First topic'), summary('t-2', 'Second topic')],
        }),
      ),
      getThread: vi.fn(async (..._args: any[]) => thread('t-2', [message('m-9', 'Second topic body')])),
    });
    const { changes } = renderInspector(client);
    await userEvent.click(await screen.findByRole('button', { name: /^general/ }));
    expect(await screen.findByText('First topic')).toBeInTheDocument();
    expect(client.listThreads).toHaveBeenCalledWith(
      expect.objectContaining({ boardId: 'brd-1', channel: 'general' }),
      expect.anything(),
    );
    await userEvent.click(screen.getByText('Second topic'));
    expect(await screen.findByText('Second topic body')).toBeInTheDocument();
    expect(changes.at(-1)).toMatchObject({ channel: 'general', thread: 't-2' });
    expect(client.getThread).toHaveBeenCalledWith(
      { boardId: 'brd-1', threadId: 't-2', includeTaskAccess: true },
      expect.anything(),
    );
  });

  it('searches threads by text and label across channels, then clears the search', async () => {
    const client = fakeClient({
      listThreads: vi.fn(async (..._args: any[]) =>
        create(board.ListThreadsResponseSchema, { threads: [summary('t-3', 'Deploy plan', 'random')] }),
      ),
    });
    renderInspector(client, { channel: 'general' });
    await userEvent.type(await screen.findByLabelText('Search threads'), 'deploy');
    await userEvent.type(screen.getByLabelText('Filter by labels'), 'state=open|ready');
    await userEvent.click(screen.getByRole('button', { name: 'Search' }));
    expect(await screen.findByText('Deploy plan')).toBeInTheDocument();
    expect(client.listThreads).toHaveBeenLastCalledWith(
      { boardId: 'brd-1', channel: '', text: 'deploy', label: ['state=open|ready'] },
      expect.anything(),
    );
    expect(screen.getByRole('heading', { name: 'Search results' })).toBeInTheDocument();
    await userEvent.click(screen.getByRole('button', { name: 'Clear search' }));
    await waitFor(() => expect(screen.queryByRole('button', { name: 'Clear search' })).toBeNull());
  });

  it('limits a search to the current channel on request', async () => {
    const client = fakeClient();
    renderInspector(client, { channel: 'general' });
    await userEvent.type(await screen.findByLabelText('Search threads'), 'x');
    await userEvent.click(screen.getByLabelText('Current channel only'));
    await userEvent.click(screen.getByRole('button', { name: 'Search' }));
    await waitFor(() =>
      expect(client.listThreads).toHaveBeenLastCalledWith(
        expect.objectContaining({ channel: 'general', text: 'x' }),
        expect.anything(),
      ),
    );
  });

  it('says when nothing matches', async () => {
    renderInspector(fakeClient(), { channel: 'general' });
    expect(await screen.findByText('No threads yet.')).toBeInTheDocument();
  });
});

describe('activity', () => {
  it('shows recent messages newest first and opens the thread at the message', async () => {
    const events = [
      create(board.EventSchema, {
        kind: 'message.posted',
        threadId: 't-1',
        channel: 'general',
        message: message('m-old', 'Older note'),
      }),
      create(board.EventSchema, {
        kind: 'message.posted',
        threadId: 't-2',
        channel: 'random',
        message: message('m-new', 'Newer note', { author: 'bob' }),
      }),
      create(board.EventSchema, {
        kind: 'message.deleted',
        threadId: 't-3',
        channel: 'random',
        message: create(board.MessageSchema, { id: 'm-del' }),
      }),
    ];
    const client = fakeClient({
      readEvents: vi.fn(async (..._args: any[]) => create(board.ReadEventsResponseSchema, { events })),
    });
    const { changes } = renderInspector(client);
    await userEvent.click(await screen.findByRole('button', { name: 'Activity' }));
    const items = await screen.findAllByRole('listitem');
    const titles = items.map((item) => item.textContent).filter((text) => /note/.test(text ?? ''));
    expect(titles[0]).toContain('Newer note');
    expect(screen.queryByText('m-del')).toBeNull();
    expect(client.readEvents).toHaveBeenCalledWith(
      expect.objectContaining({ boardId: 'brd-1', recent: true, limit: 100 }),
      expect.anything(),
    );
    await userEvent.click(screen.getByText('Newer note'));
    expect(changes.at(-1)).toMatchObject({ view: 'activity', thread: 't-2', message: 'm-new' });
  });

  it('searches activity', async () => {
    const client = fakeClient();
    renderInspector(client, { view: 'activity', channel: 'general' });
    expect(await screen.findByText('No recent activity.')).toBeInTheDocument();
    await userEvent.type(screen.getByLabelText('Search activity'), 'hello');
    await userEvent.click(screen.getByRole('button', { name: 'Search' }));
    expect(await screen.findByText('No matching activity.')).toBeInTheDocument();
    expect(client.readEvents).toHaveBeenLastCalledWith(
      expect.objectContaining({ messageFilter: expect.objectContaining({ text: 'hello' }) }),
      expect.anything(),
    );
  });
});

describe('tasks', () => {
  const entry = (id: string, text: string, state: string) =>
    create(board.TaskListEntrySchema, {
      threadId: id,
      channel: 'general',
      owner: 'alice',
      root: message(`m-${id}`, text),
      task: { state, assignee: 'bob' },
    });

  it('lists open tasks, filters them and loads more', async () => {
    const listTasks = vi
      .fn()
      .mockResolvedValueOnce(
        create(board.ListTasksResponseSchema, { tasks: [entry('t-1', 'Ship it', 'ready')], next: 'cursor-1' }),
      )
      .mockResolvedValueOnce(create(board.ListTasksResponseSchema, { tasks: [entry('t-2', 'Fix it', 'claimed')] }))
      .mockResolvedValue(create(board.ListTasksResponseSchema, { tasks: [] }));
    const client = fakeClient({ listTasks });
    renderInspector(client);
    await userEvent.click(await screen.findByRole('button', { name: 'Tasks' }));
    expect(await screen.findByText('Ship it')).toBeInTheDocument();
    expect(listTasks.mock.calls[0]![0]).toMatchObject({ boardId: 'brd-1', state: 'open', limit: 50 });
    await userEvent.click(screen.getByRole('button', { name: 'Load more tasks' }));
    expect(await screen.findByText('Fix it')).toBeInTheDocument();
    expect(listTasks.mock.calls[1]![0]).toMatchObject({ after: 'cursor-1' });
    expect(screen.queryByRole('button', { name: 'Load more tasks' })).toBeNull();

    await userEvent.selectOptions(screen.getByLabelText('Task state'), 'blocked');
    await userEvent.type(screen.getByLabelText('Task owner'), 'me');
    await userEvent.type(screen.getByLabelText('Task assignee'), 'bob');
    await userEvent.type(screen.getByLabelText('Task channel'), 'general');
    await userEvent.type(screen.getByLabelText('Task labels'), 'priority=high');
    await userEvent.click(screen.getByRole('button', { name: 'Filter tasks' }));
    await waitFor(() =>
      expect(listTasks).toHaveBeenLastCalledWith(
        expect.objectContaining({
          state: 'blocked',
          owner: 'me',
          assignee: 'bob',
          channel: 'general',
          label: ['priority=high'],
        }),
        expect.anything(),
      ),
    );
    expect(await screen.findByText('No tasks match.')).toBeInTheDocument();
  });

  it('restores task filters and keeps the blocked task open when it leaves the ready list', async () => {
    let publish!: () => void;
    const update = new Promise<void>((resolve) => {
      publish = resolve;
    });
    let blocked = false;
    const client = fakeClient({
      listTasks: vi.fn(async () => ({ tasks: blocked ? [] : [entry('t-1', 'Ship it', 'ready')] })),
      getThread: async () =>
        thread('t-1', [message('m', 'Ship it')], {
          task: blocked ? { state: 'blocked', reason: 'Deployment hold' } : { state: 'ready' },
        }),
      tail: async function* () {
        await update;
        blocked = true;
        yield create(board.EventSchema, { kind: 'task.blocked', threadId: 't-1' });
      },
    });
    renderInspector(client, {
      view: 'tasks',
      thread: 't-1',
      taskState: 'ready',
      taskLabel: ['priority=high'],
      taskChannel: 'general',
      taskAssignee: 'bob',
      taskOwner: 'alice',
    });
    const details = within(await screen.findByRole('region', { name: 'Task details' }));
    expect(details.getByText('ready')).toBeVisible();
    expect(screen.getByLabelText('Task labels')).toHaveValue('priority=high');
    await waitFor(() => expect(screen.getAllByText('Ship it')).toHaveLength(2));
    publish();
    expect(await screen.findByText('No tasks match.')).toBeVisible();
    expect(await details.findByText('Deployment hold')).toBeVisible();
    expect(details.getByText('blocked')).toBeVisible();
    expect(client.listTasks).toHaveBeenLastCalledWith(
      expect.objectContaining({
        state: 'ready',
        channel: 'general',
        label: ['priority=high'],
        assignee: 'bob',
        owner: 'alice',
      }),
      expect.anything(),
    );
  });

  it('opens a task thread', async () => {
    const client = fakeClient({
      listTasks: vi.fn(async (..._args: any[]) =>
        create(board.ListTasksResponseSchema, { tasks: [entry('t-1', 'Ship it', 'ready')] }),
      ),
    });
    const { changes } = renderInspector(client, { view: 'tasks' });
    await userEvent.click(await screen.findByText('Ship it'));
    expect(changes.at(-1)).toMatchObject({ view: 'tasks', thread: 't-1' });
  });
});

describe('posting', () => {
  it('retains a refused task draft without opening a thread or posting a message', async () => {
    const client = fakeClient({
      writeMessage: vi.fn(),
      changeTask: vi.fn().mockRejectedValue(new Error('Permission denied')),
    });
    const { changes } = renderInspector(client, { channel: 'general' });
    const form = within(await screen.findByRole('form', { name: 'New message' }));
    await userEvent.click(form.getByLabelText('Create as task'));
    await userEvent.type(form.getByLabelText('Task description'), 'Deploy');
    await userEvent.type(form.getByLabelText('Task dependencies'), 'tsk_01arz3ndektsv4rrffq69g5fav');
    await userEvent.click(form.getByRole('button', { name: 'Create task' }));
    expect(await form.findByRole('alert')).toHaveTextContent('Permission denied');
    expect(form.getByLabelText('Create as task')).toBeChecked();
    expect(form.getByLabelText('Task description')).toHaveValue('Deploy');
    expect(form.getByLabelText('Task dependencies')).toHaveValue('tsk_01arz3ndektsv4rrffq69g5fav');
    expect(form.getByLabelText('Channel')).toHaveValue('general');
    expect(changes).toHaveLength(0);
    expect(client.writeMessage).not.toHaveBeenCalled();
  });

  it('posts a message with labels and opens the new thread', async () => {
    const writeMessage = vi.fn(async (..._args: any[]) =>
      create(board.WriteResponseSchema, { threadId: 't-new', messageId: 'm-new' }),
    );
    const client = fakeClient({
      writeMessage,
      getThread: vi.fn(async (..._args: any[]) => thread('t-new', [message('m-new', 'Fresh')])),
    });
    const { changes } = renderInspector(client, { channel: 'general' });
    const form = await screen.findByRole('form', { name: 'New message' });
    expect(within(form).getByLabelText('Channel')).toHaveValue('general');
    await userEvent.type(within(form).getByLabelText('Message'), 'Fresh');
    await userEvent.type(within(form).getByLabelText('Post labels'), 'kind=note');
    await userEvent.click(within(form).getByRole('button', { name: 'Post message' }));
    await waitFor(() => expect(writeMessage).toHaveBeenCalledTimes(1));
    const request = writeMessage.mock.calls[0]![0] as board.WriteMessageRequest;
    expect(request).toMatchObject({
      boardId: 'brd-1',
      threadId: '',
      action: { case: 'post', value: { channel: 'general', labels: { kind: 'note' } } },
    });
    expect(request.idempotencyKey).toBeTruthy();
    expect(await screen.findByText('Message posted.')).toBeInTheDocument();
    expect(changes.at(-1)).toMatchObject({ thread: 't-new' });
  });

  it('refuses an empty message and a malformed label without calling the server', async () => {
    const writeMessage = vi.fn();
    renderInspector(fakeClient({ writeMessage }), { channel: 'general' });
    const form = await screen.findByRole('form', { name: 'New message' });
    await userEvent.click(within(form).getByRole('button', { name: 'Post message' }));
    expect(await within(form).findByRole('alert')).toHaveTextContent('Enter a channel and message.');
    await userEvent.type(within(form).getByLabelText('Message'), 'x');
    await userEvent.type(within(form).getByLabelText('Post labels'), 'broken');
    await userEvent.click(within(form).getByRole('button', { name: 'Post message' }));
    expect(await within(form).findByRole('alert')).toHaveTextContent('key=value');
    expect(writeMessage).not.toHaveBeenCalled();
  });

  it('reuses the idempotency key when a failed post is retried', async () => {
    const writeMessage = vi
      .fn()
      .mockRejectedValueOnce(new Error('unavailable'))
      .mockResolvedValue(create(board.WriteResponseSchema, { threadId: 't-1' }));
    renderInspector(fakeClient({ writeMessage }), { channel: 'general' });
    const form = await screen.findByRole('form', { name: 'New message' });
    await userEvent.type(within(form).getByLabelText('Message'), 'Again');
    await userEvent.click(within(form).getByRole('button', { name: 'Post message' }));
    expect(await within(form).findByRole('alert')).toHaveTextContent('unavailable');
    await userEvent.click(within(form).getByRole('button', { name: 'Post message' }));
    await waitFor(() => expect(writeMessage).toHaveBeenCalledTimes(2));
    expect(writeMessage.mock.calls[1]![0].idempotencyKey).toBe(writeMessage.mock.calls[0]![0].idempotencyKey);
  });

  it('creates a task with dependencies and an assignee', async () => {
    const changeTask = vi.fn(async (..._args: any[]) => create(board.WriteResponseSchema, { threadId: 't-task' }));
    renderInspector(fakeClient({ changeTask }), { channel: 'general' });
    const form = await screen.findByRole('form', { name: 'New message' });
    await userEvent.type(within(form).getByLabelText('Message'), 'Do the thing');
    await userEvent.click(within(form).getByLabelText('Create as task'));
    const needs = within(form).getByLabelText('Task dependencies');
    await userEvent.type(needs, 'invalid');
    await userEvent.click(within(form).getByRole('button', { name: 'Create task' }));
    expect(await within(form).findByRole('alert')).toHaveTextContent('task ID');
    expect(changeTask).not.toHaveBeenCalled();
    await userEvent.clear(needs);
    await userEvent.type(needs, '01arz3ndektsv4rrffq69g5fav #tsk_01arz3ndektsv4rrffq69g5fav');
    await userEvent.type(within(form).getByLabelText('Assign task to'), 'bob');
    await userEvent.click(within(form).getByRole('button', { name: 'Create task' }));
    await waitFor(() => expect(changeTask).toHaveBeenCalledTimes(1));
    expect(changeTask.mock.calls[0]![0]).toMatchObject({
      boardId: 'brd-1',
      action: {
        case: 'create',
        value: { needs: ['tsk_01arz3ndektsv4rrffq69g5fav'], assignee: 'bob', post: { channel: 'general' } },
      },
    });
    expect(await screen.findByText('Task created.')).toBeInTheDocument();
  });

  it('schedules a message once and on repeat', async () => {
    const createSchedule = vi.fn(async (..._args: any[]) => create(board.ScheduleSchema, { id: 's-1' }));
    renderInspector(fakeClient({ createSchedule }), { channel: 'general' });
    const form = await screen.findByRole('form', { name: 'New message' });
    await userEvent.type(within(form).getByLabelText('Message'), 'Later');
    await userEvent.selectOptions(within(form).getByLabelText('Post delivery'), 'once');
    await userEvent.click(within(form).getByRole('button', { name: 'Schedule message' }));
    expect(await within(form).findByRole('alert')).toHaveTextContent('Choose a future send time.');
    const at = new Date(Date.now() + 3_600_000);
    const local = new Date(at.getTime() - at.getTimezoneOffset() * 60_000).toISOString().slice(0, 16);
    await userEvent.type(within(form).getByLabelText('Send at'), local);
    await userEvent.selectOptions(within(form).getByLabelText('Post delivery'), 'repeat');
    await userEvent.clear(within(form).getByLabelText('Repeat every (minutes)'));
    await userEvent.type(within(form).getByLabelText('Repeat every (minutes)'), '30');
    await userEvent.clear(within(form).getByLabelText('Total deliveries'));
    await userEvent.type(within(form).getByLabelText('Total deliveries'), '3');
    await userEvent.click(within(form).getByRole('button', { name: 'Schedule message' }));
    await waitFor(() => expect(createSchedule).toHaveBeenCalledTimes(1));
    const request = createSchedule.mock.calls[0]![0] as board.CreateScheduleRequest;
    expect(request.spec).toMatchObject({
      everyMs: 1_800_000n,
      times: 3,
      target: { case: 'channel', value: 'general' },
    });
    expect(request.scheduleId).toMatch(/^sch_[0-7][0-9a-hjkmnp-tv-z]{25}$/);
    expect(await screen.findByText('Message scheduled.')).toBeInTheDocument();
  });
});

describe('schedules', () => {
  const schedule = (id: string, state: board.Schedule_State, text: string) =>
    create(board.ScheduleSchema, {
      id,
      state,
      channel: 'general',
      delivered: 1n,
      dueAtMs: 4_000_000_000_000n,
      spec: {
        firstAtMs: 1n,
        everyMs: 3_600_000n,
        times: 4,
        target: { case: 'channel', value: 'general' },
        content: { markdown: text },
      },
    });

  it('lists schedules and cancels an open one', async () => {
    const listSchedules = vi.fn(async (..._args: any[]) =>
      create(board.ListSchedulesResponseSchema, {
        schedules: [
          schedule('s-1', board.Schedule_State.PENDING, 'Stand-up'),
          schedule('s-2', board.Schedule_State.FINISHED, 'Done one'),
        ],
      }),
    );
    const cancelSchedule = vi.fn(async (..._args: any[]) => create(board.ScheduleSchema, {}));
    renderInspector(fakeClient({ listSchedules, cancelSchedule }));
    const panel = await screen.findByRole('region', { name: 'Scheduled messages' });
    expect(await within(panel).findByText('Stand-up')).toBeInTheDocument();
    expect(within(panel).getByText('Finished')).toBeInTheDocument();
    expect(within(panel).getAllByRole('button', { name: /^Cancel schedule/ })).toHaveLength(1);
    await userEvent.click(within(panel).getByRole('button', { name: 'Cancel schedule Stand-up' }));
    await waitFor(() => expect(cancelSchedule).toHaveBeenCalledWith({ boardId: 'brd-1', scheduleId: 's-1' }));
    expect(await screen.findByText('Schedule canceled.')).toBeInTheDocument();
  });

  it('refreshes schedule status and delivery details and withdraws cancellation after revocation', async () => {
    const listSchedules = vi
      .fn()
      .mockResolvedValueOnce({ schedules: [schedule('s-1', board.Schedule_State.PENDING, 'Stand-up')] })
      .mockResolvedValue({ schedules: [schedule('s-1', board.Schedule_State.ACCESS_REVOKED, 'Stand-up')] });
    renderInspector(fakeClient({ listSchedules }));
    const panel = within(await screen.findByRole('region', { name: 'Scheduled messages' }));
    expect(await panel.findByText('Pending')).toBeVisible();
    expect(panel.getByText('New thread in general')).toBeVisible();
    expect(panel.getByText('Every 60 minutes, 4 deliveries total')).toBeVisible();
    expect(panel.getByRole('button', { name: 'Cancel schedule Stand-up' })).toBeEnabled();
    await userEvent.click(panel.getByText('Refresh schedules'));
    expect(await panel.findByText('Access revoked')).toBeVisible();
    expect(panel.queryByRole('button', { name: /Cancel schedule/ })).toBeNull();
  });

  it('shows the empty state', async () => {
    renderInspector(fakeClient());
    expect(await screen.findByText('No scheduled messages.')).toBeInTheDocument();
  });
});

describe('live updates', () => {
  it('refreshes the board when the tail delivers an event and reconnects after a drop', async () => {
    let calls = 0;
    const tail = vi.fn(async function* (..._args: any[]) {
      calls += 1;
      if (calls === 1) {
        yield create(board.EventSchema, { kind: 'message.posted' });
        throw new Error('dropped');
      }
      await new Promise(() => undefined);
    });
    const client = fakeClient({ tail });
    renderInspector(client);
    await waitFor(() => expect(client.getBoard.mock.calls.length).toBeGreaterThan(1));
    await waitFor(() => expect(tail).toHaveBeenCalledTimes(2), { timeout: 4000 });
    expect(tail.mock.calls[0]![0]).toMatchObject({ boardId: 'brd-1', filter: { includeBookkeeping: true } });
  });
});

it('retries task creation with the original draft and separates a saved task from a failed thread refresh', async () => {
  const changeTask = vi
    .fn()
    .mockRejectedValueOnce(new Error('No acknowledgement'))
    .mockResolvedValue({ threadId: 'created' });
  const client = fakeClient({ changeTask, getThread: vi.fn().mockRejectedValue(new Error('Refresh failed')) });
  const { changes } = renderInspector(client, { channel: 'general' });
  const form = within(await screen.findByRole('form', { name: 'New message' }));
  await userEvent.click(form.getByLabelText('Create as task'));
  expect(form.queryByLabelText('Post delivery')).not.toBeInTheDocument();
  await userEvent.type(form.getByLabelText('Task description'), 'Deploy');
  await userEvent.type(form.getByLabelText('Assign task to'), 'bob');
  await userEvent.type(form.getByLabelText('Post labels'), 'priority=high');
  await userEvent.click(form.getByRole('button', { name: 'Create task' }));
  expect(await form.findByRole('alert')).toHaveTextContent('No acknowledgement');
  expect(form.getByLabelText('Assign task to')).toHaveValue('bob');
  expect(form.getByLabelText('Task description')).toHaveValue('Deploy');
  await userEvent.click(form.getByRole('button', { name: 'Create task' }));
  expect(await screen.findByText('Could not load the thread')).toBeVisible();
  expect(screen.getByText('Task created.')).toBeVisible();
  expect(changes.at(-1)).toMatchObject({ thread: 'created' });
  const first = changeTask.mock.calls[0]![0];
  expect(first.idempotencyKey).toBeTruthy();
  expect(first.action.value.post.labels).toEqual({ priority: 'high' });
  expect(changeTask.mock.calls[1]![0]).toEqual(first);
  expect(form.getByLabelText('Create as task')).not.toBeChecked();
  expect(form.getByLabelText('Message')).toHaveValue('');
  expect(form.getByLabelText('Post labels')).toHaveValue('');
});

it('schedules a single channel post with labels instead of writing immediately', async () => {
  const createSchedule = vi.fn().mockResolvedValue({});
  const writeMessage = vi.fn();
  renderInspector(fakeClient({ createSchedule, writeMessage }), { channel: 'general' });
  await userEvent.type(await screen.findByLabelText('Message'), 'Deploy');
  await userEvent.type(screen.getByLabelText('Post labels'), 'kind=release');
  await userEvent.selectOptions(screen.getByLabelText('Post delivery'), 'once');
  const local = '2099-02-03T12:00';
  await userEvent.type(screen.getByLabelText('Send at'), local);
  await userEvent.click(screen.getByRole('button', { name: 'Schedule message' }));
  expect(await screen.findByText('Message scheduled.')).toBeVisible();
  const spec = createSchedule.mock.calls[0]![0].spec;
  expect(spec).toMatchObject({
    target: { case: 'channel', value: 'general' },
    firstAtMs: BigInt(new Date(local).getTime()),
    labels: { kind: 'release' },
  });
  expect(spec.everyMs).toBeUndefined();
  expect(writeMessage).not.toHaveBeenCalled();
  expect(screen.getByLabelText('Post labels')).toHaveValue('');
});

it('restores a scoped activity search, refreshes matching history and leaves the focused reply intact', async () => {
  let publish!: () => void;
  const change = new Promise<void>((resolve) => {
    publish = resolve;
  });
  let current = message('m', 'Rollout');
  const client = fakeClient({
    getThread: async () => thread('t', [current]),
    readEvents: vi.fn(async () => ({
      events: current.labels.stage
        ? []
        : [create(board.EventSchema, { kind: 'message.posted', channel: 'general', threadId: 't', message: current })],
    })),
    tail: async function* () {
      await change;
      current = message('m', 'Updated', {
        labels: { stage: 'done' },
        reactions: [{ emoji: 'heart', count: 2, viewerReacted: false }],
      });
      yield create(board.EventSchema, { kind: 'reaction.added', threadId: 't' });
    },
  });
  renderInspector(client, {
    view: 'activity',
    channel: 'general',
    channelOnly: true,
    text: 'rollout',
    label: ['state=ready|shipping', 'kind'],
    thread: 't',
  });
  expect(await screen.findByLabelText('Filter by labels')).toHaveValue('state=ready|shipping\nkind');
  await waitFor(() => expect(screen.getAllByText('Rollout')).toHaveLength(2));
  expect(client.readEvents.mock.calls[0]![0]).toMatchObject({
    filter: { channel: 'general' },
    messageFilter: { text: 'rollout', label: ['state=ready|shipping', 'kind'] },
  });
  const reply = within(await screen.findByRole('form', { name: 'Reply' })).getByLabelText('Reply');
  await userEvent.type(reply, 'Draft');
  publish();
  expect(await screen.findByText('Updated')).toBeVisible();
  expect(await screen.findByText('No matching activity.')).toBeVisible();
  expect(screen.getByRole('button', { name: 'Heart, 2 reactions' })).toHaveAttribute('aria-pressed', 'false');
  expect(reply).toHaveFocus();
  expect(reply).toHaveValue('Draft');
});

it('remembers a read channel on return while a different viewer keeps their own reads', async () => {
  localStorage.setItem(seenKey(), JSON.stringify({ general: '0', random: '0' }));
  localStorage.setItem(seenKey('bob'), JSON.stringify({ general: '0', random: '0' }));
  const client = fakeClient();
  const first = renderInspector(client, { channel: 'general' });
  await screen.findByText('Ops board');
  await waitFor(() => expect(screen.getByText('general')).not.toHaveAttribute('aria-description'));
  first.unmount();
  const next = renderInspector(client, { view: 'activity' });
  await screen.findByText('Ops board');
  expect(screen.getByText('general')).not.toHaveAttribute('aria-description');
  expect(screen.getByText('random')).toHaveAttribute('aria-description', 'Unread activity');
  next.unmount();
  renderInspector(fakeClient({ getBoard: async () => boardInfo({ viewerActor: 'bob' }) }), { view: 'activity' });
  expect(await screen.findByText('general')).toHaveAttribute('aria-description', 'Unread activity');
});
