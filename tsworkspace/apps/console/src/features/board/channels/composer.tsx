import { useForm } from '@tanstack/react-form';
import { useEffect, useRef, useState } from 'react';

import { FaultAlert } from '@/components/fault-alert';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';
import { Textarea } from '@/components/ui/textarea';

import { AttachmentPicker, pasteFiles, useComposerFiles } from './attachments';
import { DeliveryFields, prepareSchedule, sendNow, type DeliveryValues, type PendingSchedule } from './delivery';
import { labelMap, taskIds } from './model';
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
  channel,
  taskView,
  onOpenThread,
}: {
  boardId: string;
  channel: string;
  // The task list filters while the Tasks view is open; the composer then only creates tasks.
  taskView: { channel: string } | undefined;
  onOpenThread: (threadId: string) => void;
}) {
  const write = useWriteMessage(boardId);
  const changeTask = useChangeTask(boardId);
  const schedule = useCreateSchedule(boardId);
  const idempotency = useIdempotencyKey();
  const pendingSchedule = useRef<PendingSchedule | undefined>(undefined);
  const notify = useNotify();
  const files = useComposerFiles(boardId);
  const [sending, setSending] = useState(false);
  const [error, setError] = useState<unknown>();
  const tasks = Boolean(taskView);
  // A file selection alone doesn't mark the form touched. Keep defaults stable across navigation.
  const [initialChannel] = useState(channel);
  const nextChannel = useRef<string | undefined>(undefined);
  const form = useForm({
    defaultValues: {
      channel: initialChannel,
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
        const clearPost = () => {
          files.clear();
          const current = formApi.state.values;
          const edited = (['channel', 'markdown', 'labels', 'needs', 'assignee'] as const).some(
            (field) => current[field] !== value[field],
          );
          formApi.reset(
            {
              ...current,
              channel: edited ? current.channel : (nextChannel.current ?? current.channel),
              markdown: current.markdown === value.markdown ? '' : current.markdown,
              labels: current.labels === value.labels ? '' : current.labels,
              needs: current.needs === value.needs ? '' : current.needs,
              assignee: current.assignee === value.assignee ? '' : current.assignee,
              asTask: false,
              delivery: sendNow,
            },
            { keepDefaultValues: true },
          );
          nextChannel.current = undefined;
        };
        const asTask = tasks || value.asTask;
        const target = value.channel.trim();
        if (!target || (!value.markdown.trim() && files.files.length === 0)) {
          throw new Error(asTask ? 'Enter a channel and task description.' : 'Enter a channel and message.');
        }
        const labels = labelMap(value.labels);
        if (!asTask && value.delivery.mode !== 'now') {
          const prepared = await prepareSchedule({
            values: value.delivery,
            target: { case: 'channel', value: target },
            markdown: value.markdown,
            labels,
            files,
            pending: pendingSchedule.current,
          });
          pendingSchedule.current = prepared.pending;
          await schedule.mutateAsync({ boardId, scheduleId: prepared.pending.id, spec: prepared.spec });
          pendingSchedule.current = undefined;
          clearPost();
          notify('Message scheduled.');
          return;
        }
        const attachmentIds = await files.upload();
        const content = { markdown: value.markdown, attachmentIds };
        let threadId: string;
        if (asTask) {
          const receipt = await changeTask.mutateAsync({
            boardId,
            idempotencyKey: idempotency.take(JSON.stringify(['task', { ...value, asTask }, attachmentIds])),
            action: {
              case: 'create',
              value: {
                post: { channel: target, content, labels },
                needs: taskIds(value.needs),
                assignee: value.assignee.trim() || undefined,
              },
            },
          });
          threadId = receipt.threadId;
        } else {
          const receipt = await write.mutateAsync({
            boardId,
            threadId: '',
            idempotencyKey: idempotency.take(JSON.stringify(['post', value, attachmentIds])),
            action: { case: 'post', value: { channel: target, content, labels } },
          });
          threadId = receipt.threadId;
        }
        idempotency.release();
        clearPost();
        notify(asTask ? 'Task created.' : 'Message posted.');
        if (threadId) onOpenThread(threadId);
      } catch (failure) {
        setError(failure);
      } finally {
        setSending(false);
      }
    },
  });

  // Navigation selects the next empty composer. Only editing Channel moves an existing draft.
  const taskChannel = taskView?.channel ?? '';
  useEffect(() => {
    const destination = tasks ? taskChannel : channel;
    if (tasks && (!destination || destination.endsWith('/'))) return;
    const values = form.state.values;
    const drafted =
      files.files.length > 0 ||
      [values.markdown, values.labels, values.needs, values.assignee].some((text) => text.trim());
    nextChannel.current = drafted ? destination : undefined;
    if (!drafted) form.setFieldValue('channel', destination);
  }, [channel, tasks]);

  const busy = sending || write.isPending || changeTask.isPending || schedule.isPending;
  return (
    <form.Subscribe selector={(state) => [tasks || state.values.asTask, state.values.delivery.mode] as const}>
      {([asTask, mode]) => (
        <form
          aria-labelledby="post-title"
          className="flex flex-col gap-3"
          noValidate
          onPaste={pasteFiles(files, busy)}
          onSubmit={(event) => {
            event.preventDefault();
            void form.handleSubmit();
          }}
        >
          <h3 id="post-title" className="text-sm font-semibold">
            {asTask ? 'New task' : 'New message'}
          </h3>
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
              <Field id="post-markdown" label={asTask ? 'Task description' : 'Message'}>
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
          {tasks ? null : (
            <form.Field name="asTask">
              {(field) => (
                <label className="flex items-center gap-2 text-[13px]">
                  <input
                    type="checkbox"
                    checked={field.state.value}
                    onChange={(event) => {
                      field.handleChange(event.target.checked);
                      if (event.target.checked) form.setFieldValue('delivery', sendNow);
                    }}
                  />
                  Create as task
                </label>
              )}
            </form.Field>
          )}
          {asTask ? (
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
          ) : null}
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
          {asTask ? null : (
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
          )}
          {error ? <FaultAlert error={error} title="Could not post" /> : null}
          <Button type="submit" disabled={busy}>
            {asTask ? 'Create task' : mode === 'now' ? 'Post message' : 'Schedule message'}
          </Button>
        </form>
      )}
    </form.Subscribe>
  );
}

export function ReplyForm({ boardId, threadId }: { boardId: string; threadId: string }) {
  const write = useWriteMessage(boardId);
  const schedule = useCreateSchedule(boardId);
  const idempotency = useIdempotencyKey();
  const pendingSchedule = useRef<PendingSchedule | undefined>(undefined);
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
        if (value.delivery.mode !== 'now') {
          const prepared = await prepareSchedule({
            values: value.delivery,
            target: { case: 'threadId', value: threadId },
            markdown: value.markdown,
            labels,
            files,
            pending: pendingSchedule.current,
          });
          pendingSchedule.current = prepared.pending;
          await schedule.mutateAsync({ boardId, scheduleId: prepared.pending.id, spec: prepared.spec });
          pendingSchedule.current = undefined;
          files.clear();
          formApi.reset({ markdown: '', labels: '', delivery: sendNow });
          notify('Reply scheduled.');
          return;
        }
        const attachmentIds = await files.upload();
        const content = { markdown: value.markdown, attachmentIds };
        await write.mutateAsync({
          boardId,
          threadId,
          idempotencyKey: idempotency.take(JSON.stringify(['reply', threadId, value, attachmentIds])),
          action: { case: 'reply', value: { content, labels } },
        });
        notify('Reply sent.');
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
      <form.Subscribe selector={(state) => state.values.delivery.mode}>
        {(mode) => (
          <Button type="submit" disabled={busy}>
            {mode === 'now' ? 'Send reply' : 'Schedule reply'}
          </Button>
        )}
      </form.Subscribe>
    </form>
  );
}
