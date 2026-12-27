import { create } from '@bufbuild/protobuf';
import { useForm } from '@tanstack/react-form';
import { useMutation, useQueryClient } from '@tanstack/react-query';
import { board } from '@trogonai/proto';
import { useEffect, useRef, useState } from 'react';

import { FaultAlert } from '@/components/fault-alert';
import { NativeSelect, TextField } from '@/components/field';
import { PageHeader } from '@/components/page-header';
import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { Label } from '@/components/ui/label';
import { Skeleton } from '@/components/ui/skeleton';
import { Textarea } from '@/components/ui/textarea';

import { useBoardClient } from '../context';
import { Markdown } from '../markdown/markdown';
import { DuplicateDialog } from './duplicate-dialog';
import { boardFieldDefinitions, FieldControl, tenantDefinitions, TenantFields, type FieldValues } from './fields';
import { CloneSection, DeleteSection, TransferSection } from './issue-actions';
import { HierarchySection, SuggestionsSection } from './issue-panels';
import { MetadataPicker } from './metadata-picker';
import {
  activeSteps,
  isDuplicateStep,
  isOpen,
  names,
  newId,
  splitList,
  statusName,
  stepOf,
  stepOptions,
} from './model';
import { useChangeStep, useUpdateIssue, useInvalidateIssues } from './mutations';
import {
  issueKeys,
  useCommentsQuery,
  useDefinitionsQuery,
  useIssueQuery,
  useMetadataQuery,
  useWorkerTaskQuery,
  useWorkflowQuery,
} from './queries';

interface EditValues {
  title: string;
  body: string;
  labels: string;
  assignees: string;
  milestone: string;
  tenantTypeId: string;
  fields: FieldValues;
  tenantFields: FieldValues;
}

const valuesOf = (issue: board.Issue): EditValues => ({
  title: issue.title,
  body: issue.body,
  labels: issue.labels.join(', '),
  assignees: issue.assignees.join(', '),
  milestone: issue.milestone ?? '',
  tenantTypeId: issue.tenantTypeId ?? '',
  fields: { ...issue.fields },
  tenantFields: { ...issue.tenantFields },
});

function changedFields(before: FieldValues, after: FieldValues) {
  const set: Record<string, board.IssueField> = {};
  const clear: string[] = [];
  for (const [id, value] of Object.entries(after)) if (!before[id] || !sameField(before[id], value)) set[id] = value;
  for (const id of Object.keys(before)) if (!after[id]) clear.push(id);
  return { set, clear };
}

const sameField = (a: board.IssueField, b: board.IssueField) => JSON.stringify(a.value) === JSON.stringify(b.value);

function mergeFields(base: FieldValues, draft: FieldValues, incoming: FieldValues) {
  const { set, clear } = changedFields(base, draft);
  const merged = { ...incoming, ...set };
  for (const id of clear) delete merged[id];
  return merged;
}

function mergeDraft(base: EditValues, draft: EditValues, incoming: EditValues): EditValues {
  const merged = { ...incoming };
  for (const key of ['title', 'body', 'labels', 'assignees', 'milestone', 'tenantTypeId'] as const) {
    if (draft[key] !== base[key]) merged[key] = draft[key];
  }
  merged.fields = mergeFields(base.fields, draft.fields, incoming.fields);
  merged.tenantFields = mergeFields(base.tenantFields, draft.tenantFields, incoming.tenantFields);
  return merged;
}

function EditForm({ boardId, issue }: { boardId: string; issue: board.Issue }) {
  const update = useUpdateIssue(boardId);
  const [initial] = useState(() => valuesOf(issue));
  const base = useRef(initial);
  const latest = useRef(issue);
  const definitions = useDefinitionsQuery(boardId, issue.channel);
  const metadata = useMetadataQuery(boardId);
  const tenant = tenantDefinitions(definitions.data ?? []);
  const boardFields = boardFieldDefinitions(metadata.data ?? []);
  const [saved, setSaved] = useState(false);
  const form = useForm({
    defaultValues: initial,
    onSubmit: ({ value }) => {
      const issue = latest.current;
      const before = valuesOf(issue);
      const board_ = changedFields(before.fields, value.fields);
      const shared = changedFields(before.tenantFields, value.tenantFields);
      setSaved(false);
      update.mutate(
        {
          issue,
          patch: {
            title: value.title.trim(),
            body: value.body,
            labels: names(splitList(value.labels)),
            assignees: names(splitList(value.assignees)),
            milestoneChange: value.milestone.trim()
              ? { case: 'milestone', value: value.milestone.trim() }
              : { case: 'clearMilestone', value: {} },
            tenantTypeChange: value.tenantTypeId
              ? { case: 'tenantTypeId', value: value.tenantTypeId }
              : { case: 'clearTenantType', value: {} },
            fields: board_.set,
            clearFields: board_.clear,
            tenantFields: shared.set,
            clearTenantFields: shared.clear,
          },
        },
        {
          onSuccess: () => {
            // Only changes since submission are still drafts when the refetch arrives.
            base.current = value;
            setSaved(form.state.values === value);
          },
        },
      );
    },
  });
  useEffect(() => {
    // Invalidation can refetch before onSuccess establishes the submitted baseline.
    if (update.isPending) return;
    const current = update.data && update.data.revision > issue.revision ? update.data : issue;
    // A failed subsequent mutation drops update.data while the query can still lag behind the last save.
    if (current.revision >= latest.current.revision) latest.current = current;
    const next = valuesOf(latest.current);
    form.reset(mergeDraft(base.current, form.state.values, next), { keepDefaultValues: true });
    base.current = next;
  }, [form, issue, update.data, update.isPending]);
  return (
    <form
      aria-label="Edit issue"
      className="flex flex-col gap-3"
      onSubmit={(event) => {
        event.preventDefault();
        event.stopPropagation();
        void form.handleSubmit();
      }}
    >
      <form.Field
        name="title"
        validators={{ onSubmit: ({ value }) => (value.trim() ? undefined : 'Title is required.') }}
      >
        {(field) => (
          <TextField
            id="edit-title"
            label="Title"
            value={field.state.value}
            error={field.state.meta.errors.map(String)[0]}
            onChange={field.handleChange}
          />
        )}
      </form.Field>
      <form.Field name="body">
        {(field) => (
          <div className="flex flex-col gap-1.5">
            <Label htmlFor="edit-body">Description</Label>
            <Textarea
              id="edit-body"
              rows={6}
              value={field.state.value}
              onChange={(event) => field.handleChange(event.target.value)}
            />
          </div>
        )}
      </form.Field>
      <div className="grid gap-3 sm:grid-cols-3">
        <form.Field name="labels">
          {(field) => (
            <TextField
              id="edit-labels"
              label="Labels"
              hint="Comma separated"
              value={field.state.value}
              onChange={field.handleChange}
            />
          )}
        </form.Field>
        <form.Field name="assignees">
          {(field) => (
            <TextField
              id="edit-assignees"
              label="Assignees"
              hint="Comma separated"
              value={field.state.value}
              onChange={field.handleChange}
            />
          )}
        </form.Field>
        <form.Field name="milestone">
          {(field) => (
            <TextField id="edit-milestone" label="Milestone" value={field.state.value} onChange={field.handleChange} />
          )}
        </form.Field>
      </div>
      <form.Subscribe selector={(state) => state.values}>
        {(values) => (
          <>
            <MetadataPicker
              boardId={boardId}
              kind="label"
              onChoose={(name) =>
                form.setFieldValue('labels', [...new Set([...splitList(values.labels), name])].join(', '))
              }
            />
            <MetadataPicker
              boardId={boardId}
              kind="milestone"
              onChoose={(name) => form.setFieldValue('milestone', name)}
            />
            {boardFields.map((def) => (
              <FieldControl
                key={def.id}
                def={def}
                value={values.fields[def.name]}
                onChange={(value) => {
                  const next = { ...values.fields };
                  if (value) next[def.name] = value;
                  else delete next[def.name];
                  form.setFieldValue('fields', next);
                }}
              />
            ))}
            <TenantFields
              issue={issue}
              types={tenant.types}
              fields={tenant.fields}
              typeId={values.tenantTypeId}
              onType={(id) => form.setFieldValue('tenantTypeId', id)}
              values={values.tenantFields}
              onField={(id, value) => {
                const next = { ...values.tenantFields };
                if (value) next[id] = value;
                else delete next[id];
                form.setFieldValue('tenantFields', next);
              }}
            />
          </>
        )}
      </form.Subscribe>
      {update.error ? <FaultAlert error={update.error} /> : null}
      {saved ? (
        <p role="status" className="text-[13px]">
          Issue saved.
        </p>
      ) : null}
      <Button type="submit" className="self-end" disabled={update.isPending}>
        Save issue
      </Button>
    </form>
  );
}

function CommentItem({ message, highlighted }: { message: board.Message; highlighted: boolean }) {
  const ref = useRef<HTMLElement>(null);
  useEffect(() => {
    if (highlighted) ref.current?.scrollIntoView?.({ block: 'center' });
  }, [highlighted]);
  return (
    <article
      ref={ref}
      id={`comment-${message.id}`}
      data-highlighted={highlighted ? 'true' : undefined}
      aria-current={highlighted ? 'true' : undefined}
      className="border-border data-[highlighted=true]:border-primary data-[highlighted=true]:ring-primary/30 rounded-md border p-3 data-[highlighted=true]:ring-2"
    >
      <p className="text-muted-foreground mb-1 text-xs">{message.author}</p>
      <Markdown source={message.content?.markdown ?? ''} />
    </article>
  );
}

function Comments({ boardId, issue, commentId }: { boardId: string; issue: board.Issue; commentId?: string }) {
  const client = useBoardClient();
  const queryClient = useQueryClient();
  const comments = useCommentsQuery(boardId, issue.threadId);
  const [text, setText] = useState('');
  const post = useMutation({
    mutationFn: () =>
      client.writeMessage({
        boardId,
        threadId: issue.threadId,
        idempotencyKey: newId('comment'),
        action: { case: 'reply', value: create(board.ReplySchema, { content: { markdown: text } }) },
      }),
    onSuccess: () => {
      setText('');
      void queryClient.invalidateQueries({ queryKey: issueKeys.thread(boardId, issue.threadId) });
    },
  });
  return (
    <section aria-label="Discussion" className="flex flex-col gap-3">
      <h2 className="text-sm font-semibold">Discussion</h2>
      {comments.error ? <FaultAlert error={comments.error} /> : null}
      {(comments.data ?? []).map((message) => (
        <CommentItem key={message.id} message={message} highlighted={message.id === commentId} />
      ))}
      {comments.data?.length === 0 ? <p className="text-muted-foreground text-sm">No comments yet.</p> : null}
      <form
        aria-label="Post comment"
        className="flex flex-col gap-2"
        onSubmit={(event) => {
          event.preventDefault();
          if (text.trim()) post.mutate();
        }}
      >
        <Label htmlFor="comment-body">Comment</Label>
        <Textarea id="comment-body" rows={3} value={text} onChange={(event) => setText(event.target.value)} />
        {post.error ? <FaultAlert error={post.error} /> : null}
        <Button type="submit" className="self-end" disabled={!text.trim() || post.isPending}>
          Post comment
        </Button>
      </form>
    </section>
  );
}

function Attachments({ boardId, issue }: { boardId: string; issue: board.Issue }) {
  const client = useBoardClient();
  const download = useMutation({
    mutationFn: async (attachment: board.IssueAttachment) => {
      const file = await client.getIssueAttachment({ boardId, issueId: issue.id, number: attachment.number });
      const url = URL.createObjectURL(new Blob([file.content as BlobPart]));
      const link = document.createElement('a');
      link.href = url;
      link.download = file.name;
      link.click();
      // Some browsers start the download after click returns, so the URL must outlive this call.
      setTimeout(() => URL.revokeObjectURL(url), 60_000);
    },
  });
  if (issue.attachments.length === 0) return null;
  return (
    <section aria-label="Attachments" className="flex flex-col gap-1.5">
      <h2 className="text-sm font-semibold">Attachments</h2>
      {issue.attachments.map((attachment) => (
        <Button
          key={attachment.number}
          type="button"
          variant="outline"
          size="sm"
          className="w-fit"
          disabled={download.isPending && download.variables?.number === attachment.number}
          onClick={() => download.mutate(attachment)}
        >
          Download {attachment.name}
        </Button>
      ))}
      {download.error ? <FaultAlert error={download.error} /> : null}
    </section>
  );
}

function Worker({ boardId, issue }: { boardId: string; issue: board.Issue }) {
  const client = useBoardClient();
  const invalidate = useInvalidateIssues(boardId);
  const task = useWorkerTaskQuery(boardId, issue.threadId);
  const enqueue = useMutation({
    mutationFn: () => client.enqueueIssue({ boardId, issueId: issue.id, idempotencyKey: `enqueue-web-${issue.id}` }),
    onSuccess: () => invalidate(),
  });
  return (
    <section aria-label="Worker task" className="flex flex-col gap-1.5">
      <h2 className="text-sm font-semibold">Worker task</h2>
      {task.error ? <FaultAlert error={task.error} /> : null}
      {task.isSuccess ? (
        <p aria-label="Worker state" className="text-[13px]">
          {task.data?.state || 'Available for manual planning'}
        </p>
      ) : null}
      {/* An issue already linked to a task cannot be queued again. */}
      {task.isSuccess && !task.data ? (
        <Button
          type="button"
          variant="outline"
          className="w-fit"
          disabled={enqueue.isPending || enqueue.isSuccess}
          onClick={() => enqueue.mutate()}
        >
          Add to worker queue
        </Button>
      ) : null}
      {enqueue.isSuccess ? (
        <p role="status" className="text-[13px]">
          Queued for a worker.
        </p>
      ) : null}
      {enqueue.error ? <FaultAlert error={enqueue.error} /> : null}
    </section>
  );
}

export type RelatedSlice = 'projects' | 'workflow' | 'automation' | 'insights' | 'inbox' | 'artifacts';

const relatedLinks: readonly { slice: RelatedSlice; label: string }[] = [
  { slice: 'projects', label: 'Projects' },
  { slice: 'workflow', label: 'Workflow' },
  { slice: 'automation', label: 'GitHub automation' },
  { slice: 'insights', label: 'Insights' },
  { slice: 'inbox', label: 'Inbox' },
  { slice: 'artifacts', label: 'Artifacts' },
];

function RelatedLinks({
  issueId,
  onOpenSlice,
}: {
  issueId: string;
  onOpenSlice: (slice: RelatedSlice, issueId: string) => void;
}) {
  return (
    <section aria-label="Related" className="flex flex-col gap-1.5">
      <h2 className="text-sm font-semibold">Related</h2>
      <div className="flex flex-wrap gap-1.5">
        {relatedLinks.map((link) => (
          <Button
            key={link.slice}
            type="button"
            variant="outline"
            size="sm"
            onClick={() => onOpenSlice(link.slice, issueId)}
          >
            {link.label}
          </Button>
        ))}
      </div>
    </section>
  );
}

export function IssueDetail({
  boardId,
  issueId,
  commentId,
  onOpenIssue,
  onOpenSlice,
  onBack,
  onDeleted = onBack,
}: {
  boardId: string;
  issueId: string;
  commentId?: string;
  onOpenIssue: (boardId: string, issueId: string) => void;
  onOpenSlice?: (slice: RelatedSlice, issueId: string) => void;
  onBack: () => void;
  /** Leaves the deleted issue; it receives the issue number to announce. */
  onDeleted?: (number: bigint) => void;
}) {
  const issue = useIssueQuery(boardId, issueId);
  const workflow = useWorkflowQuery(boardId);
  const changeStep = useChangeStep(boardId);
  const [duplicate, setDuplicate] = useState<string>();
  const steps = activeSteps(workflow.data);

  if (issue.isPending) {
    return (
      <div role="status" aria-busy="true">
        <span className="sr-only">Loading issue</span>
        <Skeleton className="h-40 w-full" />
      </div>
    );
  }
  if (issue.error) return <FaultAlert error={issue.error} title="The issue could not be loaded" />;
  const data = issue.data;
  const current = stepOf(data, steps);
  return (
    <div className="flex flex-col gap-6">
      <PageHeader
        eyebrow={`#${data.number}`}
        title={data.title}
        badge={<Badge variant="secondary">{current?.name ?? statusName(data.status)}</Badge>}
        actions={
          <Button type="button" variant="outline" onClick={onBack}>
            Back to issues
          </Button>
        }
      />
      <div className="grid gap-6 lg:grid-cols-[minmax(0,1fr)_20rem]">
        <div className="flex min-w-0 flex-col gap-6">
          {data.body ? (
            <Markdown source={data.body} />
          ) : (
            <p className="text-muted-foreground text-sm">No description.</p>
          )}
          {/* Keyed by issue only, so a status change elsewhere on the page keeps unsaved edits. */}
          <EditForm key={data.id} boardId={boardId} issue={data} />
          <Comments boardId={boardId} issue={data} commentId={commentId} />
        </div>
        <aside className="flex min-w-0 flex-col gap-6">
          {onOpenSlice ? <RelatedLinks issueId={data.id} onOpenSlice={onOpenSlice} /> : null}
          {steps.length > 0 ? (
            <div className="flex flex-col gap-1.5">
              <Label htmlFor="issue-status">Status</Label>
              <NativeSelect
                id="issue-status"
                value={current?.id ?? ''}
                options={stepOptions(steps, () => true)}
                onChange={(stepId) => {
                  const step = steps.find((item) => item.id === stepId);
                  if (!step) return;
                  if (isDuplicateStep(step)) setDuplicate(stepId);
                  else changeStep.mutate({ issue: data, stepId });
                }}
              />
              {changeStep.error ? <FaultAlert error={changeStep.error} /> : null}
            </div>
          ) : null}
          <Worker boardId={boardId} issue={data} />
          <Attachments boardId={boardId} issue={data} />
          <HierarchySection boardId={boardId} issue={data} onOpenIssue={onOpenIssue} />
          <SuggestionsSection boardId={boardId} issue={data} />
          {isOpen(data) ? (
            <CloneSection boardId={boardId} issue={data} steps={steps} onOpenIssue={onOpenIssue} />
          ) : null}
          {isOpen(data) ? <TransferSection boardId={boardId} issue={data} onOpenIssue={onOpenIssue} /> : null}
          <DeleteSection boardId={boardId} issue={data} onDeleted={() => onDeleted(data.number)} />
        </aside>
      </div>
      <DuplicateDialog
        open={Boolean(duplicate)}
        issueLabel={`#${data.number}`}
        pending={changeStep.isPending}
        error={changeStep.error}
        onCancel={() => setDuplicate(undefined)}
        onConfirm={(canonical) =>
          duplicate &&
          changeStep.mutate(
            { issue: data, stepId: duplicate, duplicateOfIssueId: canonical },
            { onSuccess: () => setDuplicate(undefined) },
          )
        }
      />
    </div>
  );
}
