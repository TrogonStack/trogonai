import { useForm } from '@tanstack/react-form';
import { useId, useState } from 'react';
import { z } from 'zod';

import { TextField, SelectField, firstMessage } from '@/components/field';
import { Button } from '@/components/ui/button';

import { DateField } from './fields';
import { healthOptions, lifecycleOptions, newIdentifier, type Health, type Lifecycle } from './model';

const required = (message: string) => z.string().trim().min(1, message);

function Submit({ label, submitting }: { label: string; submitting?: boolean }) {
  return (
    <div className="flex justify-end">
      <Button type="submit" disabled={submitting}>
        {label}
      </Button>
    </div>
  );
}

function formProps(submit: () => void) {
  return {
    noValidate: true,
    className: 'flex flex-col gap-3',
    onSubmit: (event: { preventDefault: () => void }) => {
      event.preventDefault();
      submit();
    },
  };
}

export interface PlanValues {
  name: string;
  leadId: string;
  outcome: string;
  startDate: string;
  targetDate: string;
}

const planSchema = z.object({
  name: required('Project name is required'),
  leadId: required('Lead ID is required'),
  outcome: required('Outcome is required'),
  startDate: z.string(),
  targetDate: z.string(),
});

export function PlanForm({
  initial,
  label,
  onSubmit,
}: {
  initial?: Partial<PlanValues>;
  label: string;
  onSubmit: (values: PlanValues, saved: () => void) => void;
}) {
  const id = useId();
  const form = useForm({
    defaultValues: {
      name: initial?.name ?? '',
      leadId: initial?.leadId ?? '',
      outcome: initial?.outcome ?? '',
      startDate: initial?.startDate ?? '',
      targetDate: initial?.targetDate ?? '',
    } satisfies PlanValues,
    validators: { onSubmit: planSchema },
    onSubmit: ({ value, formApi }) => onSubmit(value, () => formApi.reset()),
  });
  return (
    <form aria-label={label} {...formProps(() => void form.handleSubmit())}>
      <form.Field name="name">
        {(field) => (
          <TextField
            id={`${id}-name`}
            label="Project name"
            value={field.state.value}
            onChange={field.handleChange}
            error={firstMessage(field.state.meta.errors)}
          />
        )}
      </form.Field>
      <form.Field name="leadId">
        {(field) => (
          <TextField
            id={`${id}-lead`}
            label="Lead ID"
            value={field.state.value}
            onChange={field.handleChange}
            error={firstMessage(field.state.meta.errors)}
          />
        )}
      </form.Field>
      <form.Field name="outcome">
        {(field) => (
          <TextField
            id={`${id}-outcome`}
            label="Outcome"
            value={field.state.value}
            onChange={field.handleChange}
            error={firstMessage(field.state.meta.errors)}
          />
        )}
      </form.Field>
      <div className="grid gap-3 sm:grid-cols-2">
        <form.Field name="startDate">
          {(field) => (
            <DateField id={`${id}-start`} label="Start" value={field.state.value} onChange={field.handleChange} />
          )}
        </form.Field>
        <form.Field name="targetDate">
          {(field) => (
            <DateField id={`${id}-target`} label="Target" value={field.state.value} onChange={field.handleChange} />
          )}
        </form.Field>
      </div>
      <Submit label={label} />
    </form>
  );
}

export interface MilestoneValues {
  name: string;
  date: string;
}

const milestoneSchema = z.object({
  name: required('Milestone name is required'),
  date: required('Milestone date is required'),
});

export function MilestoneForm({
  initial,
  label,
  onSubmit,
}: {
  initial?: MilestoneValues & { id: string };
  label: string;
  onSubmit: (values: MilestoneValues, milestoneId: string, saved: () => void) => void;
}) {
  const id = useId();
  const [milestoneId, setMilestoneId] = useState(() => initial?.id ?? newIdentifier());
  const form = useForm({
    defaultValues: { name: initial?.name ?? '', date: initial?.date ?? '' } satisfies MilestoneValues,
    validators: { onSubmit: milestoneSchema },
    onSubmit: ({ value, formApi }) =>
      onSubmit(value, milestoneId, () => {
        formApi.reset();
        // A saved new milestone frees the form for the next one, which needs its own id.
        if (!initial) setMilestoneId(newIdentifier());
      }),
  });
  return (
    <form aria-label={label} {...formProps(() => void form.handleSubmit())}>
      <form.Field name="name">
        {(field) => (
          <TextField
            id={`${id}-name`}
            label="Milestone name"
            value={field.state.value}
            onChange={field.handleChange}
            error={firstMessage(field.state.meta.errors)}
          />
        )}
      </form.Field>
      <form.Field name="date">
        {(field) => (
          <DateField
            id={`${id}-date`}
            label="Milestone date"
            value={field.state.value}
            onChange={field.handleChange}
            error={firstMessage(field.state.meta.errors)}
          />
        )}
      </form.Field>
      <Submit label={label} />
    </form>
  );
}

export interface LinkValues {
  boardId: string;
  issueId: string;
  plannedStartDate: string;
  plannedTargetDate: string;
}

const linkSchema = z.object({
  boardId: required('Source board ID is required'),
  issueId: required('Issue number or ID is required'),
  plannedStartDate: z.string(),
  plannedTargetDate: z.string(),
});

export function LinkIssueForm({
  boardId,
  onSubmit,
}: {
  boardId: string;
  onSubmit: (values: LinkValues, saved: () => void) => void;
}) {
  const id = useId();
  const form = useForm({
    defaultValues: { boardId, issueId: '', plannedStartDate: '', plannedTargetDate: '' } satisfies LinkValues,
    validators: { onSubmit: linkSchema },
    // The entered issue stays until Board links it, so a refused link can be corrected and retried.
    onSubmit: ({ value, formApi }) =>
      onSubmit(value, () => formApi.reset({ ...value, issueId: '', plannedStartDate: '', plannedTargetDate: '' })),
  });
  return (
    <form aria-label="Link issue" {...formProps(() => void form.handleSubmit())}>
      <div className="grid gap-3 sm:grid-cols-2">
        <form.Field name="boardId">
          {(field) => (
            <TextField
              id={`${id}-board`}
              label="Source board ID"
              value={field.state.value}
              onChange={field.handleChange}
              error={firstMessage(field.state.meta.errors)}
            />
          )}
        </form.Field>
        <form.Field name="issueId">
          {(field) => (
            <TextField
              id={`${id}-issue`}
              label="Issue number or ID"
              value={field.state.value}
              onChange={field.handleChange}
              error={firstMessage(field.state.meta.errors)}
            />
          )}
        </form.Field>
        <form.Field name="plannedStartDate">
          {(field) => (
            <DateField
              id={`${id}-planned-start`}
              label="Planned start"
              value={field.state.value}
              onChange={field.handleChange}
            />
          )}
        </form.Field>
        <form.Field name="plannedTargetDate">
          {(field) => (
            <DateField
              id={`${id}-planned-target`}
              label="Planned target"
              value={field.state.value}
              onChange={field.handleChange}
            />
          )}
        </form.Field>
      </div>
      <Submit label="Link issue" />
    </form>
  );
}

export interface HealthValues {
  health: Health;
  occurredOn: string;
  explanation: string;
}

const healthSchema = z.object({
  health: z.enum(['on_track', 'at_risk', 'off_track']),
  occurredOn: required('Update date is required'),
  explanation: required('Explanation is required'),
});

// The caller owns the update id so a retry after a lost reply stays idempotent, and remounts the form with a new
// id once Board records the update.
export function HealthForm({
  today,
  updateId,
  onSubmit,
}: {
  today: string;
  updateId: string;
  onSubmit: (values: HealthValues, updateId: string) => void;
}) {
  const id = useId();
  const form = useForm({
    defaultValues: { health: 'on_track', occurredOn: today, explanation: '' } satisfies HealthValues as HealthValues,
    validators: { onSubmit: healthSchema },
    onSubmit: ({ value }) => onSubmit(value, updateId),
  });
  return (
    <form aria-label="Post update" {...formProps(() => void form.handleSubmit())}>
      <form.Field name="health">
        {(field) => (
          <SelectField
            id={`${id}-health`}
            label="Health"
            value={field.state.value}
            options={healthOptions()}
            onChange={field.handleChange}
          />
        )}
      </form.Field>
      <form.Field name="occurredOn">
        {(field) => (
          <DateField
            id={`${id}-on`}
            label="Update date"
            value={field.state.value}
            onChange={field.handleChange}
            error={firstMessage(field.state.meta.errors)}
          />
        )}
      </form.Field>
      <form.Field name="explanation">
        {(field) => (
          <TextField
            id={`${id}-explanation`}
            label="Explanation"
            value={field.state.value}
            onChange={field.handleChange}
            error={firstMessage(field.state.meta.errors)}
          />
        )}
      </form.Field>
      <Submit label="Post update" />
    </form>
  );
}

export function LifecycleForm({
  initial,
  onSubmit,
}: {
  initial: Lifecycle;
  onSubmit: (value: Lifecycle, saved: () => void) => void;
}) {
  const id = useId();
  const form = useForm({
    defaultValues: { lifecycle: initial as Lifecycle },
    onSubmit: ({ value, formApi }) => onSubmit(value.lifecycle, () => formApi.reset()),
  });
  return (
    <form aria-label="Change lifecycle" {...formProps(() => void form.handleSubmit())}>
      <form.Field name="lifecycle">
        {(field) => (
          <SelectField
            id={`${id}-lifecycle`}
            label="Lifecycle"
            value={field.state.value}
            options={lifecycleOptions()}
            onChange={field.handleChange}
          />
        )}
      </form.Field>
      <Submit label="Change lifecycle" />
    </form>
  );
}
