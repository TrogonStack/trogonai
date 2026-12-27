import { fromJson, toJson, type JsonValue } from '@bufbuild/protobuf';
import { useMutation, useQueryClient } from '@tanstack/react-query';
import { board } from '@trogonai/proto';
import { useState, type ReactNode } from 'react';

import { ConfirmDialog } from '@/components/confirm-dialog';
import { FaultAlert } from '@/components/fault-alert';
import { NativeSelect, TextField } from '@/components/field';
import { Button } from '@/components/ui/button';
import { Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle } from '@/components/ui/dialog';
import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';
import { Textarea } from '@/components/ui/textarea';

import { useBoardClient } from '../context';
import {
  ARTIFACTS_PLACEHOLDER,
  initialDraft,
  questionsOf,
  readAnswers,
  UPLOAD_HINT,
  type QuestionDraft,
} from './form-answers';
import { messageOf, newId } from './model';
import { issueKeys, useFormsQuery } from './queries';

export { MAX_FILES, MAX_FILE_BYTES, MAX_TOTAL_BYTES, uploadProblem } from './form-answers';

type Drafts = Record<string, QuestionDraft>;

function Hint({ id, children }: { id: string; children?: string }) {
  return children ? (
    <p id={`${id}-hint`} className="text-muted-foreground text-xs">
      {children}
    </p>
  ) : null;
}

function Question({
  question,
  draft,
  onDraft,
}: {
  question: board.IssueFormQuestion;
  draft: QuestionDraft;
  onDraft: (change: Partial<QuestionDraft>) => void;
}) {
  const id = `q-${question.id}`;
  const label = question.required ? `${question.label} (required)` : question.label;
  const input = question.input;
  const hint = (input.case === 'upload' ? [question.description, UPLOAD_HINT] : [question.description])
    .filter(Boolean)
    .join(' ');
  const describedBy = hint ? `${id}-hint` : undefined;
  if (input.case === 'multiSelect') {
    return (
      <fieldset className="flex flex-col gap-1">
        <legend className="text-[13px] font-medium">{label}</legend>
        {question.description ? <p className="text-muted-foreground text-xs">{question.description}</p> : null}
        {input.value.options.map((option) => (
          <label key={option} className="flex items-center gap-2 text-[13px]">
            <input
              type="checkbox"
              checked={draft.choices.includes(option)}
              required={input.value.requiredOptions.includes(option)}
              onChange={(event) =>
                onDraft({
                  choices: event.target.checked
                    ? [...draft.choices, option]
                    : draft.choices.filter((item) => item !== option),
                })
              }
            />
            {option}
            {input.value.requiredOptions.includes(option) ? ' (required)' : ''}
          </label>
        ))}
      </fieldset>
    );
  }
  let control: ReactNode;
  if (input.case === 'select') {
    control = (
      <NativeSelect
        id={id}
        value={draft.choice}
        options={[
          { value: '', label: 'Choose an option' },
          ...input.value.values.map((value) => ({ value, label: value })),
        ]}
        onChange={(choice) => onDraft({ choice })}
      />
    );
  } else if (input.case === 'upload') {
    control = (
      <input
        id={id}
        type="file"
        multiple
        required={question.required}
        aria-describedby={describedBy}
        onChange={(event) => onDraft({ files: [...(event.target.files ?? [])] })}
      />
    );
  } else if (input.case === 'artifacts') {
    control = (
      <Textarea
        id={id}
        rows={3}
        className="font-mono text-xs"
        placeholder={ARTIFACTS_PLACEHOLDER}
        required={question.required}
        aria-describedby={describedBy}
        value={draft.artifacts}
        onChange={(event) => onDraft({ artifacts: event.target.value })}
      />
    );
  } else if (input.case === 'textarea') {
    control = (
      <Textarea
        id={id}
        rows={4}
        required={question.required}
        aria-describedby={describedBy}
        value={draft.text}
        onChange={(event) => onDraft({ text: event.target.value })}
      />
    );
  } else {
    control = (
      <Input
        id={id}
        required={question.required}
        aria-describedby={describedBy}
        value={draft.text}
        onChange={(event) => onDraft({ text: event.target.value })}
      />
    );
  }
  return (
    <div className="flex flex-col gap-1.5">
      <Label htmlFor={id}>{label}</Label>
      {control}
      <Hint id={id}>{hint}</Hint>
    </div>
  );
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
  const [drafts, setDrafts] = useState<Drafts>(() =>
    Object.fromEntries(questionsOf(form).map((question) => [question.id, initialDraft(question)])),
  );
  // One key per distinct input, so a retry is safe and an edit is a new submission.
  const [key, setKey] = useState(() => newId('form'));
  const submit = useMutation({
    mutationFn: async () => {
      if (!title.trim()) throw new Error('Enter an issue title');
      const answers = await readAnswers(form, drafts);
      return client.submitIssueForm({
        boardId,
        id: form.id,
        formRevision: form.revision,
        title,
        answers,
        idempotencyKey: key,
      });
    },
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
      noValidate
      onSubmit={(event) => {
        event.preventDefault();
        if (!submit.isPending) submit.mutate();
      }}
    >
      {form.description ? <p className="text-muted-foreground text-[13px]">{form.description}</p> : null}
      <TextField
        id="form-title"
        label="Issue title (required)"
        value={title}
        onChange={(value) => (setTitle(value), changed())}
      />
      {form.body ? <p className="text-[13px] whitespace-pre-wrap">{form.body}</p> : null}
      {form.elements.map((element, index) =>
        element.element.case === 'instructions' ? (
          <p key={index} className="text-muted-foreground text-[13px]">
            {element.element.value}
          </p>
        ) : element.element.case === 'question' ? (
          <Question
            key={element.element.value.id}
            question={element.element.value}
            draft={drafts[element.element.value.id] ?? initialDraft(element.element.value)}
            onDraft={(change) => {
              const question = element.element.value as board.IssueFormQuestion;
              setDrafts((current) => ({
                ...current,
                [question.id]: { ...(current[question.id] ?? initialDraft(question)), ...change },
              }));
              changed();
            }}
          />
        ) : null,
      )}
      {submit.error ? <FaultAlert error={submit.error} /> : null}
      <Button type="submit" disabled={submit.isPending} className="self-end">
        Create issue
      </Button>
    </form>
  );
}

const TEMPLATE = {
  name: 'Bug report',
  channel: '',
  description: '',
  defaultTitle: '',
  elements: [
    { question: { id: 'details', label: 'What happened?', required: true, textarea: {} } },
    { question: { id: 'evidence', label: 'Supporting files', upload: {} } },
  ],
};

const FORM_ID = /^[A-Za-z0-9_-]+$/;

/** The form definition a publisher edits: everything but the id and revision, which the dialog owns. */
function editableSource(form: board.IssueFormDefinition): string {
  const {
    id: _id,
    revision: _revision,
    ...rest
  } = toJson(board.IssueFormDefinitionSchema, form) as Record<string, JsonValue>;
  return JSON.stringify(rest, null, 2);
}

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
  const [formId, setFormId] = useState(existing?.id ?? '');
  const [source, setSource] = useState(() => (existing ? editableSource(existing) : JSON.stringify(TEMPLATE, null, 2)));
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
      aria-label={existing ? 'Edit issue form' : 'Publish issue form'}
      className="flex flex-col gap-2"
      onSubmit={(event) => {
        event.preventDefault();
        try {
          setProblem(undefined);
          const id = formId.trim();
          if (!FORM_ID.test(id)) throw new Error('Enter a form ID made of letters, digits, dashes or underscores.');
          const definition = JSON.parse(source) as unknown;
          if (!definition || typeof definition !== 'object' || Array.isArray(definition))
            throw new Error('The form definition must be a JSON object.');
          const form = fromJson(board.IssueFormDefinitionSchema, definition as JsonValue);
          form.id = id;
          save.mutate(form);
        } catch (error) {
          setProblem(messageOf(error));
        }
      }}
    >
      <TextField id="form-id" label="Form ID" value={formId} disabled={Boolean(existing)} mono onChange={setFormId} />
      <Label htmlFor="form-source">Form definition (JSON)</Label>
      <Textarea
        id="form-source"
        rows={15}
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
        {existing ? 'Save changes' : 'Publish form'}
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
                <span className="flex min-w-0 flex-1 flex-col">
                  <span>{form.name}</span>
                  {form.description ? <span className="text-muted-foreground text-xs">{form.description}</span> : null}
                </span>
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
            {forms.data?.length === 0 ? (
              <p className="text-muted-foreground text-sm">No issue forms are available on this board.</p>
            ) : null}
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
