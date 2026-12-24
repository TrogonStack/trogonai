import { useForm } from '@tanstack/react-form';
import { board } from '@trogonai/proto';
import { useEffect, useRef } from 'react';
import { z } from 'zod';

import { FaultAlert } from '@/components/fault-alert';
import { FieldShell, SelectField, TextField, firstMessage } from '@/components/field';
import { Button } from '@/components/ui/button';
import { Textarea } from '@/components/ui/textarea';

import { artifactKindLabels, useSaveArtifact, type ArtifactScope } from './queries';
import { mediaTypes, toUploads, uploadProblem } from './uploads';

const kindOptions = [
  board.IssueArtifactKind.GENERIC,
  board.IssueArtifactKind.LINK,
  board.IssueArtifactKind.PLAN,
  board.IssueArtifactKind.EMBEDDED_HTML,
].map((value) => ({ value, label: artifactKindLabels[value] }));

const supportsUploads = (kind: board.IssueArtifactKind) =>
  kind === board.IssueArtifactKind.GENERIC || kind === board.IssueArtifactKind.PLAN;

const schema = z
  .object({
    kind: z.number(),
    name: z.string().trim().min(1, 'Enter a name').max(1024, 'Use 1024 characters or fewer'),
    body: z.string(),
    files: z.array(z.custom<File>((value) => value instanceof File)),
  })
  .superRefine((value, context) => {
    if (value.files.length === 0 && value.body === '') {
      context.addIssue({ code: 'custom', path: ['body'], message: 'Enter the content' });
    }
    const problem = uploadProblem(value.files);
    if (problem) context.addIssue({ code: 'custom', path: ['files'], message: problem });
  });

export function ArtifactEditor({
  scope,
  artifact,
  onDone,
  onCancel,
}: {
  scope: ArtifactScope;
  artifact: board.IssueArtifact | undefined;
  onDone: () => void;
  onCancel: () => void;
}) {
  const save = useSaveArtifact(scope);
  // One idempotency key per distinct request, so a retry of the same submission replays instead of duplicating.
  const attempt = useRef<{ fingerprint: string; key: string }>(undefined);
  const form = useForm({
    defaultValues: {
      kind: artifact?.kind ?? board.IssueArtifactKind.GENERIC,
      name: artifact?.name ?? '',
      body: artifact?.body ?? '',
      files: [] as File[],
    },
    validators: { onSubmit: schema },
    onSubmit: async ({ value }) => {
      const attachments = await toUploads(value.files);
      const body = artifact && attachments.length > 0 && artifact.body === value.body ? undefined : value.body;
      const fingerprint = JSON.stringify([
        artifact?.number.toString(),
        artifact?.revision.toString(),
        value.kind,
        value.name,
        body,
        value.files.map((file) => [file.name, file.size, file.lastModified]),
      ]);
      if (attempt.current?.fingerprint !== fingerprint) {
        attempt.current = { fingerprint, key: crypto.randomUUID() };
      }
      await save
        .mutateAsync({
          artifact,
          kind: value.kind,
          name: value.name.trim(),
          body,
          attachments,
          idempotencyKey: attempt.current.key,
        })
        .then(onDone, () => undefined);
    },
  });
  useEffect(() => document.getElementById('artifact-name')?.focus(), []);
  return (
    <form
      aria-label={artifact ? 'Edit artifact' : 'New artifact'}
      className="border-border bg-card flex flex-col gap-4 rounded-lg border p-4"
      onSubmit={(event) => {
        event.preventDefault();
        event.stopPropagation();
        void form.handleSubmit();
      }}
    >
      {artifact ? null : (
        <form.Field name="kind">
          {(field) => (
            <SelectField
              id="artifact-kind"
              label="Type"
              value={field.state.value}
              options={kindOptions}
              onChange={(value) => {
                field.handleChange(value);
                if (!supportsUploads(value)) form.setFieldValue('files', []);
              }}
            />
          )}
        </form.Field>
      )}
      <form.Field name="name">
        {(field) => (
          <TextField
            id="artifact-name"
            label="Name"
            value={field.state.value}
            onChange={field.handleChange}
            onBlur={field.handleBlur}
            error={firstMessage(field.state.meta.errors)}
          />
        )}
      </form.Field>
      <form.Field name="body">
        {(field) => {
          const error = firstMessage(field.state.meta.errors);
          return (
            <FieldShell id="artifact-body" label="Content" error={error}>
              <Textarea
                id="artifact-body"
                rows={5}
                value={field.state.value}
                aria-invalid={Boolean(error)}
                aria-describedby={error ? 'artifact-body-error' : undefined}
                className="min-h-28 font-mono text-xs"
                onChange={(event) => field.handleChange(event.target.value)}
                onBlur={field.handleBlur}
              />
            </FieldShell>
          );
        }}
      </form.Field>
      <form.Subscribe selector={(state) => state.values.kind}>
        {(kind) =>
          supportsUploads(artifact?.kind ?? kind) ? (
            <form.Field name="files">
              {(field) => {
                const error = firstMessage(field.state.meta.errors);
                return (
                  <FieldShell id="artifact-files" label="Attach images or videos" error={error}>
                    <input
                      id="artifact-files"
                      type="file"
                      multiple
                      accept={mediaTypes.join(',')}
                      aria-invalid={Boolean(error)}
                      aria-describedby={error ? 'artifact-files-error' : undefined}
                      className="text-[13px]"
                      onChange={(event) => {
                        field.handleChange(Array.from(event.target.files ?? []));
                        // The content rule depends on the attachments, so its stale submit error must not block a retry.
                        form.setFieldMeta('body', (meta) => ({
                          ...meta,
                          errorMap: { ...meta.errorMap, onSubmit: undefined },
                        }));
                      }}
                    />
                  </FieldShell>
                );
              }}
            </form.Field>
          ) : null
        }
      </form.Subscribe>
      {save.error ? <FaultAlert error={save.error} title="Could not save the artifact" /> : null}
      <div className="flex justify-end gap-2">
        <Button type="button" variant="outline" onClick={onCancel}>
          Cancel
        </Button>
        <Button type="submit" disabled={save.isPending}>
          {artifact ? 'Save artifact' : 'Create artifact'}
        </Button>
      </div>
    </form>
  );
}
