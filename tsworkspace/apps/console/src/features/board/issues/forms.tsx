import { create, fromJson, toJson, type JsonValue } from '@bufbuild/protobuf';
import { useMutation, useQueryClient } from '@tanstack/react-query';
import { board } from '@trogonai/proto';
import { useState } from 'react';

import { ConfirmDialog } from '@/components/confirm-dialog';
import { FaultAlert } from '@/components/fault-alert';
import { NativeSelect, TextField } from '@/components/field';
import { Button } from '@/components/ui/button';
import { Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle } from '@/components/ui/dialog';
import { Label } from '@/components/ui/label';
import { Textarea } from '@/components/ui/textarea';

import { useBoardClient } from '../context';
import { messageOf, newId } from './model';
import { issueKeys, useFormsQuery } from './queries';

export const MAX_FILE_BYTES = 256 * 1024;
export const MAX_FILES = 8;
export const MAX_TOTAL_BYTES = 512 * 1024;

/** Returns a message when the selection breaks an upload limit. */
export function uploadProblem(files: readonly { name: string; size: number }[]): string | undefined {
  if (files.length > MAX_FILES) return `Attach at most ${MAX_FILES} files.`;
  const big = files.find((file) => file.size > MAX_FILE_BYTES);
  if (big) return `${big.name} is larger than 256 KiB.`;
  if (files.reduce((sum, file) => sum + file.size, 0) > MAX_TOTAL_BYTES)
    return 'Attachments may total at most 512 KiB.';
  return undefined;
}

type Answers = Record<string, board.IssueFormAnswer>;

function Question({
  question,
  answer,
  onAnswer,
  onUploadError,
}: {
  question: board.IssueFormQuestion;
  answer: board.IssueFormAnswer | undefined;
  onAnswer: (value: board.IssueFormAnswer | undefined) => void;
  onUploadError: (message: string | undefined) => void;
}) {
  const id = `q-${question.id}`;
  const label = question.required ? `${question.label} (required)` : question.label;
  const set = (value: board.IssueFormAnswer['value']) => onAnswer(create(board.IssueFormAnswerSchema, { value }));
  const input = question.input;
  const text = answer?.value.case === 'text' ? answer.value.value : '';
  if (input.case === 'text')
    return (
      <TextField
        id={id}
        label={label}
        hint={question.description || undefined}
        value={text}
        onChange={(value) => set({ case: 'text', value })}
      />
    );
  if (input.case === 'textarea') {
    return (
      <div className="flex flex-col gap-1.5">
        <Label htmlFor={id}>{label}</Label>
        <Textarea
          id={id}
          rows={4}
          value={text}
          onChange={(event) => set({ case: 'text', value: event.target.value })}
        />
      </div>
    );
  }
  if (input.case === 'select') {
    const choice = answer?.value.case === 'choice' ? answer.value.value : '';
    return (
      <div className="flex flex-col gap-1.5">
        <Label htmlFor={id}>{label}</Label>
        <NativeSelect
          id={id}
          value={choice}
          options={[
            { value: '', label: 'Choose one' },
            ...input.value.values.map((value) => ({ value, label: value })),
          ]}
          onChange={(value) => (value ? set({ case: 'choice', value }) : onAnswer(undefined))}
        />
      </div>
    );
  }
  if (input.case === 'multiSelect') {
    const chosen = answer?.value.case === 'choices' ? answer.value.value.values : [];
    return (
      <fieldset className="flex flex-col gap-1">
        <legend className="text-[13px] font-medium">{label}</legend>
        {input.value.options.map((option) => (
          <label key={option} className="flex items-center gap-2 text-[13px]">
            <input
              type="checkbox"
              checked={chosen.includes(option)}
              onChange={(event) => {
                const next = event.target.checked ? [...chosen, option] : chosen.filter((item) => item !== option);
                set({ case: 'choices', value: create(board.IssueFormChoicesSchema, { values: next }) });
              }}
            />
            {option}
            {input.value.requiredOptions.includes(option) ? ' (required)' : ''}
          </label>
        ))}
      </fieldset>
    );
  }
  if (input.case === 'upload') {
    return (
      <div className="flex flex-col gap-1.5">
        <Label htmlFor={id}>{label}</Label>
        <input
          id={id}
          type="file"
          multiple
          onChange={async (event) => {
            const files = [...(event.target.files ?? [])];
            const problem = uploadProblem(files);
            onUploadError(problem);
            if (problem) {
              onAnswer(undefined);
              return;
            }
            const values = await Promise.all(
              files.map(async (file) =>
                create(board.IssueFormUploadSchema, {
                  name: file.name,
                  content: new Uint8Array(await file.arrayBuffer()),
                }),
              ),
            );
            set({ case: 'uploads', value: create(board.IssueFormUploadsSchema, { values }) });
          }}
        />
      </div>
    );
  }
  return null;
}

function FillForm({
  boardId,
  form,
  onCreated,
}: {
  boardId: string;
  form: board.IssueFormDefinition;
  onCreated: (issue: board.Issue) => void;
}) {
  const client = useBoardClient();
  const queryClient = useQueryClient();
  const [title, setTitle] = useState(form.defaultTitle);
  const [answers, setAnswers] = useState<Answers>({});
  const [uploadError, setUploadError] = useState<string>();
  // One key per distinct input, so a retry is safe and an edit is a new submission.
  const [key, setKey] = useState(() => newId('form'));
  const submit = useMutation({
    mutationFn: () =>
      client.submitIssueForm({
        boardId,
        id: form.id,
        formRevision: form.revision,
        title,
        answers,
        idempotencyKey: key,
      }),
    onSuccess: (issue) => {
      void queryClient.invalidateQueries({ queryKey: issueKeys.all(boardId) });
      onCreated(issue);
    },
  });
  const changed = () => setKey(newId('form'));
  return (
    <form
      aria-label={`Submit ${form.name}`}
      className="flex flex-col gap-3"
      onSubmit={(event) => {
        event.preventDefault();
        if (!uploadError) submit.mutate();
      }}
    >
      <TextField id="form-title" label="Title" value={title} onChange={(value) => (setTitle(value), changed())} />
      {form.elements.map((element, index) =>
        element.element.case === 'instructions' ? (
          <p key={index} className="text-muted-foreground text-[13px]">
            {element.element.value}
          </p>
        ) : element.element.case === 'question' ? (
          <Question
            key={element.element.value.id}
            question={element.element.value}
            answer={answers[element.element.value.id]}
            onUploadError={setUploadError}
            onAnswer={(value) => {
              const id = (element.element.value as board.IssueFormQuestion).id;
              setAnswers((current) => {
                const next = { ...current };
                if (value) next[id] = value;
                else delete next[id];
                return next;
              });
              changed();
            }}
          />
        ) : null,
      )}
      {uploadError ? (
        <p role="alert" className="text-danger-ink text-xs">
          {uploadError}
        </p>
      ) : null}
      {submit.error ? <FaultAlert error={submit.error} /> : null}
      <Button type="submit" disabled={submit.isPending || Boolean(uploadError)} className="self-end">
        Submit form
      </Button>
    </form>
  );
}

const TEMPLATE = {
  id: 'bug-report',
  name: 'Bug report',
  elements: [{ question: { id: 'summary', label: 'Summary', required: true, text: {} } }],
};

function Publisher({
  boardId,
  existing,
  onDone,
}: {
  boardId: string;
  existing?: board.IssueFormDefinition;
  onDone: () => void;
}) {
  const client = useBoardClient();
  const queryClient = useQueryClient();
  const [source, setSource] = useState(() =>
    JSON.stringify(existing ? toJson(board.IssueFormDefinitionSchema, existing) : TEMPLATE, null, 2),
  );
  const [problem, setProblem] = useState<string>();
  const save = useMutation({
    mutationFn: (form: board.IssueFormDefinition) =>
      client.saveIssueForm({ boardId, id: form.id, ifRevision: existing?.revision ?? 0n, form }),
    onSuccess: () => {
      void queryClient.invalidateQueries({ queryKey: issueKeys.forms(boardId) });
      onDone();
    },
  });
  return (
    <form
      aria-label="Publish issue form"
      className="flex flex-col gap-2"
      onSubmit={(event) => {
        event.preventDefault();
        try {
          setProblem(undefined);
          save.mutate(fromJson(board.IssueFormDefinitionSchema, JSON.parse(source) as JsonValue));
        } catch (error) {
          setProblem(messageOf(error));
        }
      }}
    >
      <Label htmlFor="form-source">Form definition (JSON)</Label>
      <Textarea
        id="form-source"
        rows={10}
        className="font-mono text-xs"
        value={source}
        onChange={(event) => setSource(event.target.value)}
      />
      {problem ? (
        <p role="alert" className="text-danger-ink text-xs">
          {problem}
        </p>
      ) : null}
      {save.error ? <FaultAlert error={save.error} /> : null}
      <Button type="submit" className="self-end" disabled={save.isPending}>
        Publish form
      </Button>
    </form>
  );
}

export function FormsDialog({
  boardId,
  open,
  onOpenChange,
  onCreated,
}: {
  boardId: string;
  open: boolean;
  onOpenChange: (open: boolean) => void;
  onCreated: (issue: board.Issue) => void;
}) {
  const client = useBoardClient();
  const queryClient = useQueryClient();
  const forms = useFormsQuery(boardId, open);
  const [mode, setMode] = useState<
    { kind: 'list' } | { kind: 'fill' | 'edit'; form: board.IssueFormDefinition } | { kind: 'new' }
  >({ kind: 'list' });
  const [pending, setPending] = useState<board.IssueFormDefinition>();
  const remove = useMutation({
    mutationFn: (form: board.IssueFormDefinition) =>
      client.deleteIssueForm({ boardId, id: form.id, ifRevision: form.revision }),
    onSuccess: () => queryClient.invalidateQueries({ queryKey: issueKeys.forms(boardId) }),
  });
  const back = () => setMode({ kind: 'list' });
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="max-h-[90vh] overflow-y-auto sm:max-w-xl">
        <DialogHeader>
          <DialogTitle>Issue forms</DialogTitle>
          <DialogDescription>Create issues from a published form.</DialogDescription>
        </DialogHeader>
        {forms.error || remove.error ? <FaultAlert error={forms.error ?? remove.error} /> : null}
        {mode.kind === 'list' ? (
          <div className="flex flex-col gap-2">
            {(forms.data ?? []).map((form) => (
              <div key={form.id} className="flex items-center gap-2 text-[13px]">
                <span className="min-w-0 flex-1">{form.name}</span>
                <Button type="button" size="sm" onClick={() => setMode({ kind: 'fill', form })}>
                  Use {form.name}
                </Button>
                <Button type="button" size="sm" variant="outline" onClick={() => setMode({ kind: 'edit', form })}>
                  Edit {form.name}
                </Button>
                <Button type="button" size="sm" variant="outline" onClick={() => setPending(form)}>
                  Delete {form.name}
                </Button>
              </div>
            ))}
            {forms.data?.length === 0 ? <p className="text-muted-foreground text-sm">No forms published.</p> : null}
            <Button type="button" variant="outline" className="w-fit" onClick={() => setMode({ kind: 'new' })}>
              Publish new form
            </Button>
          </div>
        ) : (
          <>
            <Button type="button" variant="ghost" size="sm" className="w-fit" onClick={back}>
              Back to forms
            </Button>
            {mode.kind === 'fill' ? (
              <FillForm
                boardId={boardId}
                form={mode.form}
                onCreated={(issue) => (onOpenChange(false), back(), onCreated(issue))}
              />
            ) : (
              <Publisher boardId={boardId} existing={mode.kind === 'edit' ? mode.form : undefined} onDone={back} />
            )}
          </>
        )}
        <ConfirmDialog
          open={Boolean(pending)}
          onOpenChange={(next) => !next && setPending(undefined)}
          icon={null}
          title="Delete issue form"
          description={`Delete ${pending?.name ?? ''}? Existing issues are kept.`}
          confirmLabel="Confirm deletion"
          onConfirm={() => {
            if (pending) remove.mutate(pending);
            setPending(undefined);
          }}
        />
      </DialogContent>
    </Dialog>
  );
}
