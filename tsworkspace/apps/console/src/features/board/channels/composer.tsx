import { useForm } from '@tanstack/react-form';
import { useState } from 'react';

import { FaultAlert } from '@/components/fault-alert';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';
import { Textarea } from '@/components/ui/textarea';

import { AttachmentPicker, pasteFiles, useComposerFiles } from './attachments';
import { DeliveryFields, deliveryTiming, sendNow, type DeliveryValues } from './delivery';
import { labelMap, newScheduleId, taskIds } from './model';
import { useNotify } from './notice';
import { useChangeTask, useCreateSchedule, useIdempotencyKey, useWriteMessage } from './queries';

function Field({ id, label, children }: { id: string; label: string; children: React.ReactNode }) {
  return (
    <div className="flex flex-col gap-1">
      <Label htmlFor={id}>{label}</Label>
      {children}
    </div>
  );
}

interface ComposerValues {
  channel: string;
  markdown: string;
  asTask: boolean;
  needs: string;
  assignee: string;
  labels: string;
  delivery: DeliveryValues;
}

export function PostComposer({
  boardId,
  defaultChannel,
  onOpenThread,
}: {
  boardId: string;
  defaultChannel: string;
  onOpenThread: (threadId: string) => void;
}) {
  const write = useWriteMessage(boardId);
  const changeTask = useChangeTask(boardId);
  const schedule = useCreateSchedule(boardId);
  const idempotency = useIdempotencyKey();
  const notify = useNotify();
  const files = useComposerFiles(boardId);
  const [sending, setSending] = useState(false);
  const [error, setError] = useState<unknown>();
  const form = useForm({
    defaultValues: {
      channel: defaultChannel,
      markdown: '',
      asTask: false,
      needs: '',
      assignee: '',
      labels: '',
      delivery: sendNow,
    } as ComposerValues,
    onSubmit: async ({ value, formApi }) => {
      setError(undefined);
      setSending(true);
      try {
        const channel = value.channel.trim();
        if (!channel) throw new Error('Enter a channel.');
        if (!value.markdown.trim() && files.files.length === 0) throw new Error('Enter a message.');
        const labels = labelMap(value.labels);
        const attachmentIds = await files.upload();
        const content = { markdown: value.markdown, attachmentIds };
        const timing = value.asTask ? undefined : deliveryTiming(value.delivery);
        let threadId = '';
        if (timing) {
          await schedule.mutateAsync({
            boardId,
            scheduleId: newScheduleId(),
            spec: { ...timing, target: { case: 'channel', value: channel }, content, labels },
          });
          notify('Message scheduled.');
        } else if (value.asTask) {
          const receipt = await changeTask.mutateAsync({
            boardId,
            idempotencyKey: idempotency.take(JSON.stringify(['task', value, attachmentIds])),
            action: {
              case: 'create',
              value: {
                post: { channel, content, labels },
                needs: taskIds(value.needs),
                assignee: value.assignee.trim() || undefined,
              },
            },
          });
          threadId = receipt.threadId;
          notify('Task created.');
        } else {
          const receipt = await write.mutateAsync({
            boardId,
            threadId: '',
            idempotencyKey: idempotency.take(JSON.stringify(['post', value, attachmentIds])),
            action: { case: 'post', value: { channel, content, labels } },
          });
          threadId = receipt.threadId;
          notify('Message posted.');
        }
        idempotency.release();
        files.clear();
        formApi.reset({ ...value, markdown: '', labels: '', needs: '', assignee: '', delivery: sendNow });
        if (threadId) onOpenThread(threadId);
      } catch (failure) {
        setError(failure);
      } finally {
        setSending(false);
      }
    },
  });
  const busy = sending || write.isPending || changeTask.isPending || schedule.isPending;
  return (
    <form
      aria-label="New message"
      className="flex flex-col gap-3"
      noValidate
      onPaste={pasteFiles(files, busy)}
      onSubmit={(event) => {
        event.preventDefault();
        void form.handleSubmit();
      }}
    >
      <h3 className="text-sm font-semibold">New message</h3>
      <form.Field name="channel">
        {(field) => (
          <Field id="post-channel" label="Channel">
            <Input
              id="post-channel"
              value={field.state.value}
              autoComplete="off"
              onChange={(event) => field.handleChange(event.target.value)}
            />
          </Field>
        )}
      </form.Field>
      <form.Field name="markdown">
        {(field) => (
          <Field id="post-markdown" label="Message">
            <Textarea
              id="post-markdown"
              rows={4}
              value={field.state.value}
              onChange={(event) => field.handleChange(event.target.value)}
            />
          </Field>
        )}
      </form.Field>
      <AttachmentPicker idPrefix="post" files={files} disabled={busy} />
      <form.Field name="asTask">
        {(field) => (
          <label className="flex items-center gap-2 text-[13px]">
            <input
              type="checkbox"
              checked={field.state.value}
              onChange={(event) => field.handleChange(event.target.checked)}
            />
            Create as task
          </label>
        )}
      </form.Field>
      <form.Subscribe selector={(state) => state.values.asTask}>
        {(asTask) =>
          asTask ? (
            <fieldset className="flex flex-col gap-2">
              <legend className="text-muted-foreground text-xs">Task options</legend>
              <form.Field name="needs">
                {(field) => (
                  <Field id="post-needs" label="Task dependencies">
                    <Input
                      id="post-needs"
                      placeholder="Task IDs separated by spaces or commas"
                      value={field.state.value}
                      onChange={(event) => field.handleChange(event.target.value)}
                    />
                  </Field>
                )}
              </form.Field>
              <form.Field name="assignee">
                {(field) => (
                  <Field id="post-assignee" label="Assign task to">
                    <Input
                      id="post-assignee"
                      placeholder="Actor ID, or leave unassigned"
                      value={field.state.value}
                      onChange={(event) => field.handleChange(event.target.value)}
                    />
                  </Field>
                )}
              </form.Field>
            </fieldset>
          ) : null
        }
      </form.Subscribe>
      <form.Field name="labels">
        {(field) => (
          <Field id="post-labels" label="Post labels">
            <Textarea
              id="post-labels"
              rows={2}
              placeholder="key=value"
              value={field.state.value}
              onChange={(event) => field.handleChange(event.target.value)}
            />
          </Field>
        )}
      </form.Field>
      <form.Subscribe selector={(state) => state.values.asTask}>
        {(asTask) =>
          asTask ? null : (
            <form.Field name="delivery">
              {(field) => (
                <DeliveryFields
                  idPrefix="post"
                  label="Post delivery"
                  value={field.state.value}
                  onChange={field.handleChange}
                />
              )}
            </form.Field>
          )
        }
      </form.Subscribe>
      {error ? <FaultAlert error={error} title="Could not post" /> : null}
      <Button type="submit" disabled={busy}>
        Post message
      </Button>
    </form>
  );
}

export function ReplyForm({ boardId, threadId }: { boardId: string; threadId: string }) {
  const write = useWriteMessage(boardId);
  const schedule = useCreateSchedule(boardId);
  const idempotency = useIdempotencyKey();
  const notify = useNotify();
  const files = useComposerFiles(boardId);
  const [sending, setSending] = useState(false);
  const [error, setError] = useState<unknown>();
  const form = useForm({
    defaultValues: { markdown: '', labels: '', delivery: sendNow } as Omit<
      ComposerValues,
      'channel' | 'asTask' | 'needs' | 'assignee'
    >,
    onSubmit: async ({ value, formApi }) => {
      setError(undefined);
      setSending(true);
      try {
        if (!value.markdown.trim() && files.files.length === 0) throw new Error('Enter a reply.');
        const labels = labelMap(value.labels);
        const attachmentIds = await files.upload();
        const content = { markdown: value.markdown, attachmentIds };
        const timing = deliveryTiming(value.delivery);
        if (timing) {
          await schedule.mutateAsync({
            boardId,
            scheduleId: newScheduleId(),
            spec: { ...timing, target: { case: 'threadId', value: threadId }, content, labels },
          });
          notify('Reply scheduled.');
        } else {
          await write.mutateAsync({
            boardId,
            threadId,
            idempotencyKey: idempotency.take(JSON.stringify(['reply', threadId, value, attachmentIds])),
            action: { case: 'reply', value: { content, labels } },
          });
          notify('Reply sent.');
        }
        idempotency.release();
        files.clear();
        formApi.reset({ markdown: '', labels: '', delivery: sendNow });
      } catch (failure) {
        setError(failure);
      } finally {
        setSending(false);
      }
    },
  });
  const busy = sending || write.isPending || schedule.isPending;
  return (
    <form
      aria-label="Reply"
      className="flex flex-col gap-3"
      noValidate
      onPaste={pasteFiles(files, busy)}
      onSubmit={(event) => {
        event.preventDefault();
        void form.handleSubmit();
      }}
    >
      <form.Field name="markdown">
        {(field) => (
          <Field id="reply-markdown" label="Reply">
            <Textarea
              id="reply-markdown"
              rows={3}
              value={field.state.value}
              onChange={(event) => field.handleChange(event.target.value)}
            />
          </Field>
        )}
      </form.Field>
      <AttachmentPicker idPrefix="reply" files={files} disabled={busy} />
      <form.Field name="labels">
        {(field) => (
          <Field id="reply-labels" label="Reply labels">
            <Textarea
              id="reply-labels"
              rows={2}
              placeholder="key=value"
              value={field.state.value}
              onChange={(event) => field.handleChange(event.target.value)}
            />
          </Field>
        )}
      </form.Field>
      <form.Field name="delivery">
        {(field) => (
          <DeliveryFields
            idPrefix="reply"
            label="Reply delivery"
            value={field.state.value}
            onChange={field.handleChange}
          />
        )}
      </form.Field>
      {error ? <FaultAlert error={error} title="Could not send" /> : null}
      <Button type="submit" disabled={busy}>
        Send reply
      </Button>
    </form>
  );
}
