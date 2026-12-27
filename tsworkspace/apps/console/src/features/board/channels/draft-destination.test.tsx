import { create } from '@bufbuild/protobuf';
import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { board } from '@trogonai/proto';
import { beforeEach, expect, it, vi } from 'vitest';

import { fakeClient, renderInspector } from './test-support';

beforeEach(() => localStorage.clear());

it('keeps a message addressed to its original channel when navigating elsewhere', async () => {
  const writeMessage = vi.fn(async (_request: board.WriteMessageRequest) => create(board.WriteResponseSchema, {}));
  renderInspector(fakeClient({ writeMessage }), { channel: 'general' });
  const form = within(await screen.findByRole('form', { name: 'New message' }));
  await userEvent.type(form.getByLabelText('Message'), 'General only');
  await userEvent.click(screen.getByRole('button', { name: /^random/ }));
  expect(form.getByLabelText('Channel')).toHaveValue('general');
  await userEvent.click(form.getByRole('button', { name: 'Post message' }));
  await waitFor(() => expect(writeMessage).toHaveBeenCalled());
  expect(writeMessage.mock.calls[0]![0].action).toMatchObject({ case: 'post', value: { channel: 'general' } });
});

it('keeps an attachment-only draft addressed to its original channel across views', async () => {
  renderInspector(fakeClient(), { channel: 'general', taskChannel: 'ops' });
  const form = within(await screen.findByRole('form', { name: 'New message' }));
  await userEvent.upload(form.getByLabelText('Attach files'), new File(['body'], 'draft.txt', { type: 'text/plain' }));
  await userEvent.click(screen.getByRole('button', { name: 'Tasks' }));
  expect(form.getByLabelText('Channel')).toHaveValue('general');
  await userEvent.click(screen.getByRole('button', { name: /^random/ }));
  expect(form.getByLabelText('Channel')).toHaveValue('general');
  expect(form.getByText('draft.txt')).toBeVisible();
});

it.each(['route', 'field'])('uses the new %s destination after a schedule completes', async (change) => {
  let finish!: () => void;
  const pending = new Promise<void>((resolve) => {
    finish = resolve;
  });
  const createSchedule = vi.fn(async () => {
    await pending;
    return create(board.ScheduleSchema, { state: board.Schedule_State.PENDING });
  });
  renderInspector(fakeClient({ createSchedule }), { channel: 'general' });
  const form = within(await screen.findByRole('form', { name: 'New message' }));
  await userEvent.type(form.getByLabelText('Message'), 'Later');
  await userEvent.selectOptions(form.getByLabelText('Post delivery'), 'once');
  await userEvent.type(form.getByLabelText('Send at'), '2099-01-01T12:00');
  await userEvent.click(form.getByRole('button', { name: 'Schedule message' }));
  await waitFor(() => expect(createSchedule).toHaveBeenCalled());
  if (change === 'route') {
    await userEvent.click(screen.getByRole('button', { name: /^random/ }));
  } else {
    await userEvent.clear(form.getByLabelText('Channel'));
    await userEvent.type(form.getByLabelText('Channel'), 'random');
  }
  finish();
  await screen.findByText('Message scheduled.');
  expect(form.getByLabelText('Channel')).toHaveValue('random');
  expect(form.getByLabelText('Message')).toHaveValue('');
});
