import { create } from '@bufbuild/protobuf';
import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { board } from '@trogonai/proto';
import { beforeEach, describe, expect, it, vi } from 'vitest';

import { fakeClient, message, renderInspector, thread } from './test-support';

const ok = () => create(board.WriteResponseSchema, { threadId: 't-1' });
const open = { channel: 'general', thread: 't-1' };

beforeEach(() => localStorage.clear());

describe('thread view', () => {
  it('prompts to open a thread when none is selected', async () => {
    renderInspector(fakeClient());
    expect(await screen.findByText('Open a thread to read and reply.')).toBeInTheDocument();
  });

  it('shows messages, rendered markdown, attachments, labels and reactions', async () => {
    const rich = message('m-1', '', {
      labels: { kind: 'note' },
      reactions: [create(board.MessageReactionSchema, { emoji: 'thumbs_up', count: 2, viewerReacted: true })],
      content: {
        markdown: 'Hello **bold** [site](https://example.com) <script>alert(1)</script>',
        attachments: [{ id: 'a-1', name: 'report.pdf', size: 2048n }],
      } as board.Message['content'],
    });
    renderInspector(fakeClient({ getThread: vi.fn(async (..._args: any[]) => thread('t-1', [rich])) }), open);
    const article = await screen.findByRole('article', { name: 'Message from alice' });
    expect(within(article).getByText('bold').tagName).toBe('STRONG');
    const link = within(article).getByRole('link', { name: 'site' });
    expect(link).toHaveAttribute('href', 'https://example.com/');
    expect(link).toHaveAttribute('rel', expect.stringContaining('noopener'));
    expect(article.querySelector('script')).toBeNull();
    expect(within(article).getByText(/kind/)).toBeInTheDocument();
    expect(within(article).getByRole('button', { name: 'Download report.pdf' })).toBeInTheDocument();
    expect(within(article).getByRole('button', { name: 'Thumbs up, 2 reactions' })).toHaveAttribute(
      'aria-pressed',
      'true',
    );
  });

  it('marks the deep-linked message and shows deleted messages', async () => {
    const deleted = create(board.MessageSchema, { id: 'm-2', author: 'bob', revision: 2n });
    renderInspector(
      fakeClient({ getThread: vi.fn(async (..._args: any[]) => thread('t-1', [message('m-1', 'one'), deleted])) }),
      {
        ...open,
        message: 'm-1',
      },
    );
    expect(await screen.findByText('This message was deleted.')).toBeInTheDocument();
    expect(document.querySelector('[data-message="m-1"]')).toHaveAttribute('data-highlight', 'true');
  });

  it('shows a load failure', async () => {
    renderInspector(
      fakeClient({
        getThread: vi.fn(async (..._args: any[]) => {
          throw new Error('gone');
        }),
      }),
      open,
    );
    expect(await screen.findByText('Could not load the thread')).toBeInTheDocument();
  });

  it('replies with labels', async () => {
    const writeMessage = vi.fn(async (..._args: any[]) => ok());
    renderInspector(fakeClient({ writeMessage }), open);
    const form = await screen.findByRole('form', { name: 'Reply' });
    await userEvent.type(within(form).getByLabelText('Reply'), 'Thanks');
    await userEvent.type(within(form).getByLabelText('Reply labels'), 'kind=ack');
    await userEvent.click(within(form).getByRole('button', { name: 'Send reply' }));
    await waitFor(() => expect(writeMessage).toHaveBeenCalledTimes(1));
    expect(writeMessage.mock.calls[0]![0]).toMatchObject({
      boardId: 'brd-1',
      threadId: 't-1',
      action: { case: 'reply', value: { labels: { kind: 'ack' } } },
    });
    expect(await screen.findByText('Reply sent.')).toBeInTheDocument();
  });

  it('edits a message with the current revision and skips an unchanged edit', async () => {
    const writeMessage = vi.fn(async (..._args: any[]) => ok());
    renderInspector(fakeClient({ writeMessage }), open);
    await userEvent.click(await screen.findByRole('button', { name: 'Edit message' }));
    const editor = screen.getByRole('form', { name: 'Message editor' });
    await userEvent.click(within(editor).getByRole('button', { name: 'Save edit' }));
    expect(writeMessage).not.toHaveBeenCalled();
    await userEvent.click(screen.getByRole('button', { name: 'Edit message' }));
    const field = screen.getByRole('textbox', { name: 'Edit message' });
    await userEvent.clear(field);
    await userEvent.type(field, 'changed');
    await userEvent.click(screen.getByRole('button', { name: 'Save edit' }));
    await waitFor(() => expect(writeMessage).toHaveBeenCalledTimes(1));
    expect(writeMessage.mock.calls[0]![0]).toMatchObject({
      threadId: 't-1',
      action: { case: 'edit', value: { messageId: 'm-1', ifRevision: 1n, content: { markdown: 'changed' } } },
    });
    expect(await screen.findByText('Message edited.')).toBeInTheDocument();
  });

  it('asks before deleting and can keep the message', async () => {
    const writeMessage = vi.fn(async (..._args: any[]) => ok());
    renderInspector(fakeClient({ writeMessage }), open);
    await userEvent.click(await screen.findByRole('button', { name: 'Delete message' }));
    await userEvent.click(screen.getByRole('button', { name: 'Keep message' }));
    expect(writeMessage).not.toHaveBeenCalled();
    await userEvent.click(screen.getByRole('button', { name: 'Delete message' }));
    await userEvent.click(screen.getByRole('button', { name: 'Confirm delete' }));
    await waitFor(() => expect(writeMessage).toHaveBeenCalledTimes(1));
    expect(writeMessage.mock.calls[0]![0]).toMatchObject({ action: { case: 'delete', value: { messageId: 'm-1' } } });
  });

  it('hides edit and delete without permission', async () => {
    renderInspector(
      fakeClient({
        getThread: vi.fn(async (..._args: any[]) =>
          thread('t-1', [message('m-1', 'x', { canEdit: false, canLabel: false })]),
        ),
      }),
      open,
    );
    await screen.findByRole('article');
    expect(screen.queryByRole('button', { name: 'Edit message' })).toBeNull();
    expect(screen.queryByRole('button', { name: 'Delete message' })).toBeNull();
    expect(screen.queryByRole('button', { name: 'Edit labels' })).toBeNull();
  });

  it('adds a label conditioned on absence and removes one conditioned on its value', async () => {
    const writeMessage = vi.fn(async (..._args: any[]) => ok());
    renderInspector(
      fakeClient({
        writeMessage,
        getThread: vi.fn(async (..._args: any[]) => thread('t-1', [message('m-1', 'x', { labels: { kind: 'note' } })])),
      }),
      open,
    );
    await userEvent.click(await screen.findByRole('button', { name: 'Edit labels' }));
    const editor = screen.getByRole('form', { name: 'Label editor' });
    await userEvent.type(within(editor).getByLabelText('Label key'), 'priority');
    await userEvent.type(within(editor).getByLabelText('Label value'), 'high');
    await userEvent.click(within(editor).getByRole('button', { name: 'Save label' }));
    await waitFor(() => expect(writeMessage).toHaveBeenCalledTimes(1));
    const first = writeMessage.mock.calls[0]![0] as board.WriteMessageRequest;
    expect(first.action.case).toBe('labels');
    expect(first.action.value).toMatchObject({
      messageId: 'm-1',
      changes: [{ key: 'priority', value: 'high', condition: { case: 'absent' } }],
    });

    await userEvent.click(await screen.findByRole('button', { name: 'Edit label kind' }));
    await userEvent.click(screen.getByRole('button', { name: 'Remove label' }));
    await waitFor(() => expect(writeMessage).toHaveBeenCalledTimes(2));
    expect((writeMessage.mock.calls[1]![0] as board.WriteMessageRequest).action.value).toMatchObject({
      changes: [{ key: 'kind', condition: { case: 'equals', value: 'note' } }],
    });
  });

  it('adds and removes reactions', async () => {
    const changeMessageReaction = vi.fn(async (..._args: any[]) => create(board.WriteResponseSchema, {}));
    renderInspector(
      fakeClient({
        changeMessageReaction,
        getThread: vi.fn(async (..._args: any[]) =>
          thread('t-1', [
            message('m-1', 'x', {
              reactions: [create(board.MessageReactionSchema, { emoji: 'tada', count: 1, viewerReacted: true })],
            }),
          ]),
        ),
      }),
      open,
    );
    await userEvent.click(await screen.findByRole('button', { name: 'Tada, 1 reaction' }));
    await waitFor(() => expect(changeMessageReaction).toHaveBeenCalledTimes(1));
    expect(changeMessageReaction.mock.calls[0]![0]).toMatchObject({ messageId: 'm-1', emoji: 'tada', remove: true });
    await userEvent.click(screen.getByRole('button', { name: 'Thumbs up' }));
    await waitFor(() => expect(changeMessageReaction).toHaveBeenCalledTimes(2));
    expect(changeMessageReaction.mock.calls[1]![0]).toMatchObject({ remove: false });
  });
});

it.each(['edit', 'labels', 'delete'])('keeps a rejected %s open without replacing a concurrent write', async (kind) => {
  const writeMessage = vi.fn().mockRejectedValue(new Error('Revision conflict'));
  const current = message('m', 'Original', { revision: 3n, labels: { stage: 'ready' } });
  renderInspector(fakeClient({ getThread: async () => thread('t-1', [current]), writeMessage }), open);
  const click = async (name: string) => userEvent.click(await screen.findByRole('button', { name }));
  if (kind === 'delete') {
    await click('Delete message');
    await click('Confirm delete');
  } else if (kind === 'labels') {
    await click('Edit label stage');
    await userEvent.type(screen.getByLabelText('Label value'), ' draft');
    await click('Save label');
  } else {
    await click('Edit message');
    await userEvent.type(screen.getByLabelText('Edit message'), ' draft');
    await click('Save edit');
  }
  expect(await screen.findByRole('alert')).toHaveTextContent('Revision conflict');
  const action = writeMessage.mock.calls[0]![0].action;
  expect(action).toMatchObject({ case: kind, value: { messageId: 'm' } });
  if (kind === 'labels') {
    expect(action.value.changes[0]).toMatchObject({
      key: 'stage',
      value: 'ready draft',
      condition: { case: 'equals', value: 'ready' },
    });
    expect(screen.getByLabelText('Label value')).toHaveValue('ready draft');
  } else {
    expect(action.value.ifRevision).toBe(3n);
    if (kind === 'edit') expect(screen.getByLabelText('Edit message')).toHaveValue('Original draft');
    else expect(screen.getByText('Original')).toBeVisible();
  }
});

it.each(['once', 'repeat'])(
  'schedules a reply %s without an immediate write and preserves a denied draft',
  async (mode) => {
    const createSchedule = vi.fn().mockRejectedValueOnce(new Error('Schedule denied')).mockResolvedValue({});
    const writeMessage = vi.fn();
    renderInspector(fakeClient({ createSchedule, writeMessage }), open);
    const form = within(await screen.findByRole('form', { name: 'Reply' }));
    await userEvent.type(form.getByLabelText('Reply'), 'Follow up');
    await userEvent.type(form.getByLabelText('Reply labels'), 'kind=review');
    await userEvent.selectOptions(form.getByLabelText('Reply delivery'), mode);
    const local = '2099-02-03T12:00';
    await userEvent.type(form.getByLabelText('Send at'), local);
    if (mode === 'repeat') await userEvent.clear(form.getByLabelText('Total deliveries'));
    await userEvent.click(form.getByRole('button', { name: 'Schedule reply' }));
    expect(await form.findByRole('alert')).toHaveTextContent('Schedule denied');
    expect(form.getByLabelText('Reply')).toHaveValue('Follow up');
    expect(form.getByLabelText('Send at')).toHaveValue(local);
    await userEvent.click(form.getByRole('button', { name: 'Schedule reply' }));
    expect(await screen.findByText('Reply scheduled.')).toBeVisible();
    const spec = createSchedule.mock.calls[1]![0].spec;
    expect(spec).toMatchObject({
      target: { case: 'threadId', value: 't-1' },
      firstAtMs: BigInt(new Date(local).getTime()),
      labels: { kind: 'review' },
      content: { markdown: 'Follow up' },
    });
    expect(spec.everyMs).toBe(mode === 'repeat' ? 86400000n : undefined);
    expect(spec.times).toBeUndefined();
    expect(writeMessage).not.toHaveBeenCalled();
    expect(form.getByLabelText('Reply')).toHaveValue('');
  },
);
