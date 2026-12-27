import { create } from '@bufbuild/protobuf';
import { useForm } from '@tanstack/react-form';
import { board } from '@trogonai/proto';
import { useId, useState } from 'react';

import { FieldShell, NativeSelect, TextField } from '@/components/field';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';
import { Textarea } from '@/components/ui/textarea';

import { boardFieldDefinitions, FieldControl, tenantDefinitions, TenantFields, type FieldValues } from './fields';
import { MetadataPicker } from './metadata-picker';
import { creatableStep, splitList, stepOptions } from './model';
import { useDefinitionsQuery, useMetadataQuery } from './queries';
import { withUnlisted, withUnlistedType } from './unlisted';

export interface IssueDraft {
  title: string;
  body: string;
  stepId: string;
  channel: string;
  labels: string;
  assignees: string;
  milestone: string;
  issueType: string;
  tenantTypeId: string;
  fields: FieldValues;
  tenantFields: FieldValues;
}

export function emptyDraft(stepId: string, channel = ''): IssueDraft {
  return {
    title: '',
    body: '',
    stepId,
    channel,
    labels: '',
    assignees: '',
    milestone: '',
    issueType: '',
    tenantTypeId: '',
    fields: {},
    tenantFields: {},
  };
}

export function draftOf(request: board.CreateIssueRequest): IssueDraft {
  return {
    title: request.title,
    body: request.body,
    stepId: request.workflowStepId ?? '',
    channel: request.channel,
    labels: request.labels.join(', '),
    assignees: request.assignees.join(', '),
    milestone: request.milestone ?? '',
    issueType: request.issueType ?? '',
    tenantTypeId: request.tenantTypeId ?? '',
    fields: { ...request.fields },
    tenantFields: { ...request.tenantFields },
  };
}

export function requestOf(boardId: string, draft: IssueDraft, idempotencyKey?: string): board.CreateIssueRequest {
  return create(board.CreateIssueRequestSchema, {
    boardId,
    channel: draft.channel.trim(),
    title: draft.title.trim(),
    body: draft.body,
    labels: splitList(draft.labels),
    assignees: splitList(draft.assignees),
    ...(draft.milestone.trim() ? { milestone: draft.milestone.trim() } : {}),
    ...(draft.issueType.trim() ? { issueType: draft.issueType.trim() } : {}),
    fields: { ...draft.fields },
    ...(draft.tenantTypeId ? { tenantTypeId: draft.tenantTypeId } : {}),
    tenantFields: { ...draft.tenantFields },
    ...(draft.stepId ? { workflowStepId: draft.stepId } : {}),
    ...(idempotencyKey ? { idempotencyKey } : {}),
  });
}

interface Props {
  boardId: string;
  steps: readonly board.BoardWorkflowStep[];
  initial: IssueDraft;
  submitLabel: string;
  pending: boolean;
  onSubmit: (draft: IssueDraft) => void;
  onChange?: (draft: IssueDraft) => void;
  onCancel?: () => void;
  /** Board channels offered as suggestions; the channel stays free text. */
  channels?: readonly string[];
}

export function DraftForm({
  boardId,
  steps,
  initial,
  submitLabel,
  pending,
  onSubmit,
  onChange,
  onCancel,
  channels = [],
}: Props) {
  const form = useForm({
    defaultValues: initial,
    onSubmit: ({ value }) => onSubmit(value),
    listeners: { onChange: ({ formApi }) => onChange?.(formApi.state.values) },
  });
  const choices = stepOptions(steps, creatableStep);
  // Shared definitions are scoped by channel: reload them once a channel change is committed.
  const [definitionChannel, setDefinitionChannel] = useState(initial.channel.trim());
  const suggestions = useId();
  const definitions = useDefinitionsQuery(boardId, definitionChannel);
  const metadata = useMetadataQuery(boardId);
  const tenant = tenantDefinitions(definitions.data ?? []);
  // Values the draft starts with stay editable even where this catalog does not list them.
  const tenantTypes = withUnlistedType(tenant.types, initial.tenantTypeId);
  const tenantFields = withUnlisted(tenant.fields, initial.tenantFields, (def) => def.id, initial.tenantTypeId);
  const boardFields = withUnlisted(boardFieldDefinitions(metadata.data ?? []), initial.fields, (def) => def.name);
  return (
    <form
      aria-label="Issue draft"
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
            id="draft-title"
            label="Title"
            value={field.state.value}
            error={field.state.meta.errors.map(String)[0]}
            onChange={field.handleChange}
            onBlur={field.handleBlur}
          />
        )}
      </form.Field>
      <form.Field name="body">
        {(field) => (
          <div className="flex flex-col gap-1.5">
            <Label htmlFor="draft-body">Description</Label>
            <Textarea
              id="draft-body"
              rows={5}
              value={field.state.value}
              onChange={(event) => field.handleChange(event.target.value)}
            />
          </div>
        )}
      </form.Field>
      <div className="grid gap-3 sm:grid-cols-2">
        {choices.length > 0 ? (
          <form.Field name="stepId">
            {(field) => (
              <div className="flex flex-col gap-1.5">
                <Label htmlFor="draft-status">Status</Label>
                <NativeSelect
                  id="draft-status"
                  value={field.state.value || choices[0]!.value}
                  options={choices}
                  onChange={field.handleChange}
                />
              </div>
            )}
          </form.Field>
        ) : null}
        <form.Field name="channel">
          {(field) => (
            <FieldShell id="draft-channel" label="Channel">
              <Input
                id="draft-channel"
                name="draft-channel"
                className="h-8"
                autoComplete="off"
                spellCheck={false}
                list={channels.length > 0 ? suggestions : undefined}
                value={field.state.value}
                onChange={(event) => field.handleChange(event.target.value)}
                onBlur={() => {
                  field.handleBlur();
                  setDefinitionChannel(field.state.value.trim());
                }}
              />
              {channels.length > 0 ? (
                <datalist id={suggestions}>
                  {channels.map((channel) => (
                    <option key={channel} value={channel} />
                  ))}
                </datalist>
              ) : null}
            </FieldShell>
          )}
        </form.Field>
        <form.Field name="labels">
          {(field) => (
            <TextField
              id="draft-labels"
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
              id="draft-assignees"
              label="Assignees"
              hint="Comma separated"
              value={field.state.value}
              onChange={field.handleChange}
            />
          )}
        </form.Field>
        <form.Field name="milestone">
          {(field) => (
            <TextField id="draft-milestone" label="Milestone" value={field.state.value} onChange={field.handleChange} />
          )}
        </form.Field>
        <form.Field name="issueType">
          {(field) => (
            <TextField id="draft-type" label="Issue type" value={field.state.value} onChange={field.handleChange} />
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
              types={tenantTypes}
              fields={tenantFields}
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
      <div className="flex justify-end gap-2">
        {onCancel ? (
          <Button type="button" variant="outline" onClick={onCancel}>
            Cancel
          </Button>
        ) : null}
        <Button type="submit" disabled={pending}>
          {submitLabel}
        </Button>
      </div>
    </form>
  );
}
