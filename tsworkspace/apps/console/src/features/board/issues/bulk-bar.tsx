import { board } from '@trogonai/proto';
import { useState } from 'react';

import { FaultAlert } from '@/components/fault-alert';
import { NativeSelect } from '@/components/field';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';

import { FieldControl, tenantDefinitions, type FieldValues } from './fields';
import { bulkStep, stepOptions } from './model';
import { bulkSummary, useBulkApply, type BulkAction } from './mutations';
import { useDefinitionsQuery } from './queries';

const KINDS = [
  ['status', 'Status'],
  ['addLabel', 'Add label'],
  ['removeLabel', 'Remove label'],
  ['addAssignee', 'Add assignee'],
  ['removeAssignee', 'Remove assignee'],
  ['milestone', 'Set milestone'],
  ['clearMilestone', 'Clear milestone'],
  ['sharedFields', 'Shared fields'],
] as const;

type Kind = (typeof KINDS)[number][0];

const BLANK_VALUE: Partial<Record<Kind, string>> = {
  addLabel: 'Enter a label.',
  removeLabel: 'Enter a label.',
  addAssignee: 'Enter an assignee.',
  removeAssignee: 'Enter an assignee.',
  milestone: 'Enter a milestone.',
};

export function BulkBar({
  boardId,
  selected,
  steps,
  onDone,
}: {
  boardId: string;
  selected: readonly board.Issue[];
  steps: readonly board.BoardWorkflowStep[];
  onDone: () => void;
}) {
  const [kind, setKind] = useState<Kind>('status');
  const [value, setValue] = useState('');
  const [stepId, setStepId] = useState('');
  const [typeChange, setTypeChange] = useState('keep');
  const [applied, setApplied] = useState<Record<string, boolean>>({});
  const [fieldValues, setFieldValues] = useState<Record<string, board.IssueField | undefined>>({});
  const [invalid, setInvalid] = useState('');
  const apply = useBulkApply(boardId);
  const definitions = useDefinitionsQuery(boardId, selected[0]?.channel ?? '');
  const { types, fields } = tenantDefinitions(definitions.data ?? []);
  const choices = stepOptions(steps, bulkStep);
  if (selected.length === 0 && !apply.data) return null;

  const run = () => {
    const blank = BLANK_VALUE[kind];
    if (blank && !value.trim()) return setInvalid(blank);
    if (kind === 'sharedFields' && typeChange === 'keep' && !fields.some((field) => applied[field.id]))
      return setInvalid('Choose a shared type or field to apply.');
    setInvalid('');
    let action: BulkAction;
    if (kind === 'status') action = { kind, stepId: stepId || choices[0]?.value || '' };
    else if (kind === 'clearMilestone') action = { kind };
    else if (kind === 'sharedFields') {
      const picked: Record<string, board.IssueField | null> = {};
      for (const field of fields) if (applied[field.id]) picked[field.id] = fieldValues[field.id] ?? null;
      action = { kind, typeChange, fields: picked };
    } else action = { kind, value: value.trim() };
    apply.mutate({ issues: selected, action }, { onSuccess: () => onDone() });
  };

  return (
    <section aria-label="Bulk actions" className="border-border bg-card flex flex-col gap-3 rounded-lg border p-3">
      {selected.length > 0 ? (
        <div className="flex flex-wrap items-end gap-2">
          <span className="text-[13px] font-medium">{selected.length} selected</span>
          <NativeSelect
            label="Bulk action"
            className="w-44"
            value={kind}
            options={KINDS.map(([id, label]) => ({ value: id, label }))}
            onChange={(next) => {
              setKind(next);
              setInvalid('');
            }}
          />
          {kind === 'status' ? (
            <NativeSelect
              label="Bulk status"
              className="w-44"
              value={stepId || choices[0]?.value || ''}
              options={choices}
              onChange={setStepId}
            />
          ) : null}
          {BLANK_VALUE[kind] ? (
            <Input
              aria-label="Bulk value"
              className="h-8 w-48"
              value={value}
              onChange={(event) => {
                setValue(event.target.value);
                setInvalid('');
              }}
            />
          ) : null}
          <Button type="button" disabled={apply.isPending} onClick={run}>
            Apply to selected
          </Button>
          <Button
            type="button"
            variant="ghost"
            onClick={() => {
              setInvalid('');
              onDone();
            }}
          >
            Clear selection
          </Button>
        </div>
      ) : null}
      {selected.length > 0 && kind === 'sharedFields' ? (
        <div className="flex flex-col gap-3">
          <NativeSelect
            label="Shared type change"
            className="w-56"
            value={typeChange}
            options={[
              { value: 'keep', label: 'Keep current type' },
              { value: 'clear', label: 'Clear shared type' },
              ...types.filter((type) => !type.retired).map((type) => ({ value: type.id, label: type.name })),
            ]}
            onChange={(next) => {
              setTypeChange(next);
              setInvalid('');
            }}
          />
          {fields
            .filter((field) => !field.retired)
            .map((field) => (
              <div key={field.id} className="flex items-start gap-2">
                <input
                  type="checkbox"
                  aria-label={`Apply ${field.name}`}
                  checked={Boolean(applied[field.id])}
                  onChange={(event) => {
                    const checked = event.target.checked;
                    setApplied((current) => ({ ...current, [field.id]: checked }));
                    setInvalid('');
                  }}
                  className="mt-1"
                />
                <FieldControl
                  def={field}
                  value={fieldValues[field.id]}
                  onChange={(next) => {
                    setFieldValues((current) => ({ ...current, [field.id]: next }));
                    setApplied((current) => ({ ...current, [field.id]: true }));
                  }}
                />
              </div>
            ))}
        </div>
      ) : null}
      {invalid ? (
        <p role="alert" className="text-destructive text-[13px]">
          {invalid}
        </p>
      ) : null}
      {apply.error ? <FaultAlert error={apply.error} /> : null}
      {apply.data ? (
        <div role="status" className="text-[13px]">
          <p>{bulkSummary(apply.data)}</p>
          {apply.data.failures.length > 0 ? (
            <ul>
              {apply.data.failures.map((failure) => (
                <li key={String(failure.number)}>
                  #{String(failure.number)} {failure.message}
                </li>
              ))}
            </ul>
          ) : null}
        </div>
      ) : null}
    </section>
  );
}

export type { FieldValues };
