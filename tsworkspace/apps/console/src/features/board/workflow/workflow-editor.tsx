import { useForm } from '@tanstack/react-form';
import type { board } from '@trogonai/proto';
import { ArrowDownIcon, ArrowUpIcon } from 'lucide-react';
import { useId, useState } from 'react';
import { z } from 'zod';

import { FaultAlert } from '@/components/fault-alert';
import { FieldShell, NativeSelect, SelectField, TextField, firstMessage } from '@/components/field';
import { PageHeader } from '@/components/page-header';
import { Button } from '@/components/ui/button';
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog';
import { Skeleton } from '@/components/ui/skeleton';

import {
  activeSteps,
  baseLabel,
  baseStatusOptions,
  newStepId,
  replacementRequired,
  retiredSteps,
  workflowErrorMessage,
} from './model';
import { useCreateStep, useRetireStep, useUpdateStep, useWorkflowQuery } from './queries';

const addSchema = z.object({
  name: z.string().trim().min(1, 'Step name is required').max(128),
  baseStatus: z.number(),
  position: z.number().int().min(0, 'Position must be zero or more'),
  makeDefault: z.boolean(),
});

function AddStepForm({
  workflow,
  boardId,
  onError,
}: {
  workflow: board.BoardWorkflow;
  boardId: string;
  onError: (error: unknown) => void;
}) {
  const id = useId();
  const create = useCreateStep(boardId);
  const form = useForm({
    defaultValues: { name: '', baseStatus: 3, position: 0, makeDefault: false },
    validators: { onSubmit: addSchema },
    onSubmit: async ({ value, formApi }) => {
      try {
        await create.mutateAsync({
          ifRevision: workflow.revision,
          stepId: newStepId(),
          name: value.name.trim(),
          baseStatus: value.baseStatus,
          position: value.position,
          makeDefault: value.makeDefault,
        });
        formApi.reset();
        onError(undefined);
      } catch (error) {
        onError(error);
      }
    },
  });
  return (
    <form
      aria-label="Add a step"
      noValidate
      className="border-border bg-card flex flex-col gap-3 rounded-lg border p-4"
      onSubmit={(event) => {
        event.preventDefault();
        void form.handleSubmit();
      }}
    >
      <h2 className="text-sm font-semibold">Add a step</h2>
      <div className="grid gap-3 sm:grid-cols-3">
        <form.Field name="name">
          {(field) => (
            <TextField
              id={`${id}-name`}
              label="Step name"
              value={field.state.value}
              onChange={field.handleChange}
              error={firstMessage(field.state.meta.errors)}
            />
          )}
        </form.Field>
        <form.Field name="baseStatus">
          {(field) => (
            <SelectField
              id={`${id}-base`}
              label="Base status"
              value={field.state.value}
              options={baseStatusOptions()}
              onChange={field.handleChange}
            />
          )}
        </form.Field>
        <form.Field name="position">
          {(field) => (
            <TextField
              id={`${id}-position`}
              label="Position"
              type="number"
              value={field.state.value}
              onChange={(value) => field.handleChange(value === '' ? Number.NaN : Number(value))}
              error={firstMessage(field.state.meta.errors)}
            />
          )}
        </form.Field>
      </div>
      <form.Field name="makeDefault">
        {(field) => (
          <label className="flex items-center gap-2 text-[13px]">
            <input
              type="checkbox"
              checked={field.state.value}
              onChange={(event) => field.handleChange(event.target.checked)}
            />
            Default for this base status
          </label>
        )}
      </form.Field>
      <div className="flex justify-end">
        <Button type="submit" disabled={create.isPending}>
          Add step
        </Button>
      </div>
    </form>
  );
}

function StepRow({
  step,
  index,
  count,
  workflow,
  boardId,
  onError,
  onRetire,
}: {
  step: board.BoardWorkflowStep;
  index: number;
  count: number;
  workflow: board.BoardWorkflow;
  boardId: string;
  onError: (error: unknown) => void;
  onRetire: (step: board.BoardWorkflowStep) => void;
}) {
  const update = useUpdateStep(boardId);
  const [name, setName] = useState(step.name);
  const send = (change: { name?: string; position?: number; makeDefault?: boolean }) =>
    update.mutate(
      { ifRevision: workflow.revision, stepId: step.id, ...change },
      { onSuccess: () => onError(undefined), onError },
    );
  return (
    <li className="workflow-row border-border flex flex-wrap items-center gap-2 border-b py-2" inert={update.isPending}>
      <input
        aria-label={`Name for ${step.name}`}
        maxLength={128}
        value={name}
        className="border-input bg-card h-8 min-w-40 flex-1 rounded-lg border px-2.5 text-[13px]"
        onChange={(event) => setName(event.target.value)}
      />
      <span className="text-[13px]">{baseLabel(step.baseStatus)}</span>
      <span className="text-muted-foreground text-xs">{`${step.issueCount} issues, ${step.ruleCount} rules`}</span>
      <Button type="button" variant="outline" size="sm" onClick={() => send({ name })}>
        Rename
      </Button>
      <Button
        type="button"
        variant="outline"
        size="icon-sm"
        title="Move up"
        aria-label={`Move ${step.name} up`}
        disabled={index === 0}
        onClick={() => send({ position: index - 1 })}
      >
        <ArrowUpIcon aria-hidden="true" />
      </Button>
      <Button
        type="button"
        variant="outline"
        size="icon-sm"
        title="Move down"
        aria-label={`Move ${step.name} down`}
        disabled={index === count - 1}
        onClick={() => send({ position: index + 1 })}
      >
        <ArrowDownIcon aria-hidden="true" />
      </Button>
      <Button
        type="button"
        variant="outline"
        size="sm"
        disabled={step.defaultForBase}
        onClick={() => send({ makeDefault: true })}
      >
        {step.defaultForBase ? 'Default' : 'Make default'}
      </Button>
      <Button type="button" variant="outline" size="sm" onClick={() => onRetire(step)}>
        Retire
      </Button>
    </li>
  );
}

function RetireDialog({
  step: chosen,
  workflow,
  boardId,
  onClose,
  onError,
}: {
  step: board.BoardWorkflowStep | undefined;
  workflow: board.BoardWorkflow;
  boardId: string;
  onClose: () => void;
  onError: (error: unknown) => void;
}) {
  const retire = useRetireStep(boardId);
  const [replacement, setReplacement] = useState('');
  const [failure, setFailure] = useState<unknown>();
  // Read the step from the loaded workflow so a reload after a refusal shows, and confirms, its current counts.
  const step = chosen ? (workflow.steps.find((item) => item.id === chosen.id) ?? chosen) : undefined;
  const candidates = step
    ? activeSteps(workflow.steps).filter((item) => item.id !== step.id && item.baseStatus === step.baseStatus)
    : [];
  const required = step ? replacementRequired(step, candidates.length) : false;
  const done = () => {
    setReplacement('');
    setFailure(undefined);
    onClose();
  };
  // A pending retirement keeps the dialog open, so its reply can never close a dialog opened for another step.
  return (
    <Dialog open={step !== undefined} onOpenChange={(open) => (open || retire.isPending ? undefined : done())}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>Retire step</DialogTitle>
          <DialogDescription>
            {step ? `${step.name} has ${step.issueCount} issues and ${step.ruleCount} rule references.` : ''}
          </DialogDescription>
        </DialogHeader>
        {failure ? (
          <FaultAlert error={new Error(workflowErrorMessage(failure))} title="Could not retire the step" />
        ) : null}
        {step && required && candidates.length === 0 ? (
          <p className="text-[13px]">Add another {baseLabel(step.baseStatus)} step before retiring this one.</p>
        ) : (
          <FieldShell id="retire-replacement" label="Replacement">
            <NativeSelect
              id="retire-replacement"
              value={replacement}
              options={[
                { value: '', label: required ? 'Choose a replacement' : 'No replacement' },
                ...candidates.map((item) => ({ value: item.id, label: item.name })),
              ]}
              onChange={setReplacement}
            />
          </FieldShell>
        )}
        <DialogFooter>
          <Button type="button" variant="outline" disabled={retire.isPending} onClick={done}>
            Cancel
          </Button>
          <Button
            type="button"
            disabled={retire.isPending || !step || (required && replacement === '')}
            onClick={() => {
              if (!step) return;
              retire.mutate(
                {
                  ifRevision: workflow.revision,
                  stepId: step.id,
                  replacementStepId: replacement || undefined,
                  confirmedIssueCount: step.issueCount,
                  confirmedRuleCount: step.ruleCount,
                },
                {
                  onSuccess: () => {
                    onError(undefined);
                    done();
                  },
                  // Every refusal stays in the dialog. A changed workflow or changed reference counts reload
                  // the workflow, so the dialog shows the current counts and a retry confirms them.
                  onError: setFailure,
                },
              );
            }}
          >
            Retire step
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}

export function WorkflowEditor({ boardId }: { boardId: string }) {
  const query = useWorkflowQuery(boardId);
  const [failure, setFailure] = useState<unknown>();
  const [retiring, setRetiring] = useState<board.BoardWorkflowStep>();
  const workflow = query.data;
  const steps = workflow ? activeSteps(workflow.steps) : [];
  const retired = workflow ? retiredSteps(workflow.steps) : [];
  return (
    <div className="flex flex-col gap-6">
      <PageHeader
        eyebrow="Board"
        title="Workflow"
        description={workflow ? `Revision ${workflow.revision}` : undefined}
      />
      {query.isError ? (
        <FaultAlert error={new Error(workflowErrorMessage(query.error))} title="Could not load the workflow" />
      ) : !workflow ? (
        <div role="status" aria-label="Loading workflow" className="flex flex-col gap-2">
          <Skeleton className="h-8 w-full" />
          <Skeleton className="h-8 w-full" />
        </div>
      ) : (
        <>
          {failure ? (
            <FaultAlert error={new Error(workflowErrorMessage(failure))} title="Could not change the workflow" />
          ) : null}
          <ul aria-label="Workflow steps" className="flex flex-col">
            {steps.map((step, index) =>
              workflow.canEdit ? (
                <StepRow
                  key={`${step.id}:${step.name}`}
                  step={step}
                  index={index}
                  count={steps.length}
                  workflow={workflow}
                  boardId={boardId}
                  onError={setFailure}
                  onRetire={setRetiring}
                />
              ) : (
                <li
                  key={step.id}
                  className="workflow-row border-border flex flex-wrap items-center gap-3 border-b py-2 text-[13px]"
                >
                  <span className="font-medium">{step.name}</span>
                  <span>{baseLabel(step.baseStatus)}</span>
                  <span className="text-muted-foreground text-xs">{`${step.issueCount} issues, ${step.ruleCount} rules`}</span>
                  {step.defaultForBase ? <span>Default</span> : null}
                </li>
              ),
            )}
          </ul>
          {workflow.canEdit ? (
            <AddStepForm workflow={workflow} boardId={boardId} onError={setFailure} />
          ) : (
            <p className="text-muted-foreground text-[13px]">You can view this workflow but not change it.</p>
          )}
          {retired.length > 0 ? (
            <details className="text-[13px]">
              <summary className="cursor-pointer font-medium">Retired steps</summary>
              <div className="mt-2 flex flex-col gap-1">
                {retired.map((step) => {
                  const replacement = workflow.steps.find((item) => item.id === step.replacementStepId);
                  return (
                    <p key={step.id} className="text-muted-foreground">
                      {`${step.name} (${baseLabel(step.baseStatus)})${replacement ? ` → ${replacement.name}` : ''}`}
                    </p>
                  );
                })}
              </div>
            </details>
          ) : null}
          <RetireDialog
            step={retiring}
            workflow={workflow}
            boardId={boardId}
            onClose={() => setRetiring(undefined)}
            onError={setFailure}
          />
        </>
      )}
    </div>
  );
}
