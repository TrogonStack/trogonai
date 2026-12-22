import { useForm } from '@tanstack/react-form';
import type { board } from '@trogonai/proto';
import { z } from 'zod';

import { FaultAlert } from '@/components/fault-alert';
import { SelectField, TextField, firstMessage } from '@/components/field';
import { Button } from '@/components/ui/button';

import { useTriageAction, type TriageDecision } from './queries';

const actionOptions = [
  { value: '', label: 'Choose action' },
  { value: 'take', label: 'Take' },
  { value: 'reassign', label: 'Reassign' },
  { value: 'accept', label: 'Accept' },
  { value: 'decline', label: 'Decline' },
  { value: 'snooze', label: 'Snooze' },
  { value: 'duplicate', label: 'Mark duplicate' },
] as const;

type ActionName = (typeof actionOptions)[number]['value'];
type FieldName = 'reviewer' | 'classification' | 'assignee' | 'reason' | 'minutes' | 'target';

const actionFields: Record<Exclude<ActionName, ''>, readonly { name: FieldName; label: string }[]> = {
  take: [],
  reassign: [{ name: 'reviewer', label: 'Reviewer' }],
  accept: [
    { name: 'classification', label: 'Classification' },
    { name: 'assignee', label: 'Assignee' },
  ],
  decline: [{ name: 'reason', label: 'Reason' }],
  snooze: [{ name: 'minutes', label: 'Snooze minutes' }],
  duplicate: [{ name: 'target', label: 'Canonical issue' }],
};

const draftSchema = z
  .object({
    action: z.string(),
    reviewer: z.string(),
    classification: z.string(),
    assignee: z.string(),
    reason: z.string(),
    minutes: z.string(),
    target: z.string(),
  })
  .superRefine((draft, context) => {
    if (draft.action === '') return;
    for (const { name, label } of actionFields[draft.action as Exclude<ActionName, ''>]) {
      const value = draft[name].trim();
      if (value === '') {
        context.addIssue({ code: 'custom', path: [name], message: `${label} is required.` });
      } else if (name === 'minutes' && !(Number.isFinite(Number(value)) && Number(value) > 0)) {
        context.addIssue({ code: 'custom', path: [name], message: 'Enter a positive number of minutes.' });
      }
    }
  });

type Draft = z.infer<typeof draftSchema>;

const emptyDraft: Draft = {
  action: '',
  reviewer: '',
  classification: '',
  assignee: '',
  reason: '',
  minutes: '',
  target: '',
};

function decisionOf(draft: Draft): TriageDecision | undefined {
  switch (draft.action as ActionName) {
    case 'take':
      return { action: 'take' };
    case 'reassign':
      return { action: 'reassign', reviewer: draft.reviewer.trim() };
    case 'accept':
      return { action: 'accept', classification: draft.classification.trim(), assignee: draft.assignee.trim() };
    case 'decline':
      return { action: 'decline', reason: draft.reason.trim() };
    case 'snooze':
      return { action: 'snooze', minutes: Number(draft.minutes) };
    case 'duplicate':
      return { action: 'duplicate', target: draft.target.trim() };
    default:
      return undefined;
  }
}

export const isDecided = (entry: board.IssueTriageEntry) =>
  entry.state === 'accepted' || entry.state === 'declined' || entry.state === 'duplicate';

export function TriageControls({ boardId, entry }: { boardId: string; entry: board.IssueTriageEntry }) {
  const mutation = useTriageAction(boardId);
  const form = useForm({
    defaultValues: emptyDraft,
    validators: { onSubmit: draftSchema },
    onSubmit: async ({ value }) => {
      const decision = decisionOf(value);
      if (!decision) return;
      await mutation.mutateAsync({ entry, decision }).catch(() => undefined);
    },
  });
  if (isDecided(entry)) return null;
  return (
    <form
      aria-label={`Triage ${entry.id}`}
      noValidate
      className="flex flex-wrap items-end gap-3"
      onSubmit={(event) => {
        event.preventDefault();
        void form.handleSubmit();
      }}
    >
      <form.Field name="action">
        {(field) => (
          <SelectField
            id={`triage-${entry.id}-action`}
            label="Triage action"
            className="w-44"
            value={field.state.value as ActionName}
            options={actionOptions}
            onChange={(value) => {
              field.handleChange(value);
              mutation.reset();
            }}
          />
        )}
      </form.Field>
      <form.Subscribe selector={(state) => state.values.action}>
        {(action) =>
          action === ''
            ? null
            : actionFields[action as Exclude<ActionName, ''>].map(({ name, label }) => (
                <form.Field key={`${action}-${name}`} name={name}>
                  {(field) => (
                    <TextField
                      id={`triage-${entry.id}-${name}`}
                      label={label}
                      className="w-44"
                      type={name === 'minutes' ? 'number' : 'text'}
                      value={field.state.value}
                      onChange={field.handleChange}
                      onBlur={field.handleBlur}
                      error={firstMessage(field.state.meta.errors)}
                    />
                  )}
                </form.Field>
              ))
        }
      </form.Subscribe>
      <form.Subscribe selector={(state) => state.values.action}>
        {(action) => (
          <Button type="submit" disabled={action === '' || mutation.isPending}>
            Apply
          </Button>
        )}
      </form.Subscribe>
      {mutation.error ? (
        <div className="w-full">
          <FaultAlert error={mutation.error} title="Could not apply the triage action" />
        </div>
      ) : null}
    </form>
  );
}
