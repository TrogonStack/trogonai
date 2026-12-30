import { useForm } from '@tanstack/react-form';
import { useMutation, useQueryClient } from '@tanstack/react-query';
import { useMemo, useRef, useState } from 'react';

import { Button } from '@/components/ui/button';
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog';
import { Segmented } from '@/components/ui/segmented';
import { Textarea } from '@/components/ui/textarea';

import type { Workflow, WorkflowClient } from './client';
import { Failure } from './common';
import { editorSchema, inputsSchema, type ManualInputs, readRecipe, starter, type Starter } from './recipes';

export type Operation =
  | { kind: 'create' }
  | { kind: 'start'; workflow: Workflow; inputs: ManualInputs }
  | { kind: 'edit' | 'delete' | 'toggle'; workflow: Workflow };
type Props = {
  operation: Operation;
  client: WorkflowClient;
  close: () => void;
  started: (name: string, id: string) => void;
};

export function WorkflowDialog({ operation, client, close, started }: Props) {
  const queries = useQueryClient();
  const original = operation.kind === 'create' ? undefined : operation.workflow;
  const [template, setTemplate] = useState<Starter>('manual');
  const example = useMemo(() => starter(template), [template]);
  const inputs = operation.kind === 'start' ? operation.inputs : { keys: [], includes: false };
  const request = useRef<{ inputs: string; id: string }>(undefined);
  const change = useMutation({
    mutationFn: async (values?: { recipe: string; enabled: boolean } | { inputs: string }) => {
      if (operation.kind === 'start' && values && 'inputs' in values) {
        if (request.current?.inputs !== values.inputs)
          request.current = { inputs: values.inputs, id: crypto.randomUUID() };
        const { name, revision } = operation.workflow;
        const { run } = await client.startRun({
          name,
          revision,
          requestId: request.current.id,
          inputsJson: values.inputs,
        });
        if (!run?.id) throw new Error('The service did not return a run ID. Check history before retrying.');
        return run;
      }
      if (operation.kind === 'delete') {
        await client.deleteWorkflow({ name: operation.workflow.name, expectedRevision: operation.workflow.revision });
        return;
      }
      if (operation.kind === 'toggle') {
        const { name, recipe, enabled, revision } = operation.workflow;
        await client.saveWorkflow({ name, recipe, enabled: !enabled, expectedRevision: revision });
        return;
      }
      if (values && 'recipe' in values) {
        const parsed = readRecipe(values.recipe).data;
        if (!parsed) throw new Error('Enter a valid recipe.');
        await client.saveWorkflow({
          ...values,
          name: parsed.name,
          enabled: !!parsed.on && values.enabled,
          expectedRevision: original?.revision ?? '',
        });
      }
    },
    onSuccess: (run) => {
      if (run) {
        queries.setQueryData(['workflows', 'run', run.id], run);
        started(run.workflow, run.id);
      }
      close();
    },
    onSettled: () => queries.invalidateQueries({ queryKey: ['workflows'] }),
  });
  const editor = useForm({
    defaultValues: { recipe: original?.recipe ?? example, enabled: original?.enabled ?? false },
    validators: { onSubmit: editorSchema(original?.name) },
    onSubmit: ({ value }) => change.mutate(value),
  });
  const start = useForm({
    defaultValues: { inputs: JSON.stringify(Object.fromEntries(inputs.keys.map((key) => [key, ''])), null, 2) },
    validators: { onSubmit: inputsSchema(inputs) },
    onSubmit: ({ value }) => change.mutate(value),
  });
  const editing = operation.kind === 'edit' || operation.kind === 'create';
  const running = operation.kind === 'start';
  const deleting = operation.kind === 'delete';
  const action = editing
    ? 'Save workflow'
    : running
      ? 'Start run'
      : deleting
        ? 'Delete workflow'
        : original?.enabled
          ? 'Disable trigger'
          : 'Enable trigger';
  const busy = change.isPending;
  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open && !busy) close();
      }}
    >
      <DialogContent className="max-h-[92dvh] overflow-y-auto sm:max-w-xl" showCloseButton={!busy}>
        <DialogHeader>
          <DialogTitle className="pr-8 wrap-anywhere">
            {operation.kind === 'create' ? 'New workflow' : operation.kind === 'edit' ? 'Edit workflow' : action}{' '}
            {original && <span className="text-muted-foreground">· {original.name}</span>}
          </DialogTitle>
          <DialogDescription>
            {editing
              ? 'Edit the YAML or paste JSON. Set name and choose an agent profile configured on the server.'
              : running
                ? 'Supply the declared inputs as JSON. Manual runs work even with triggers disabled.'
                : deleting
                  ? 'This removes the saved recipe and stops future triggers. You cannot undo this action.'
                  : original?.enabled
                    ? 'Stop automatic starts. Manual runs remain available.'
                    : 'Matching events will start this recipe automatically.'}
          </DialogDescription>
        </DialogHeader>
        <form
          className="flex min-w-0 flex-col gap-4"
          onSubmit={(event) => {
            event.preventDefault();
            if (busy) return;
            if (editing) void editor.handleSubmit();
            else if (running) void start.handleSubmit();
            else change.mutate(undefined);
          }}
        >
          {original && (
            <p className="text-muted-foreground text-xs wrap-anywhere">
              Revision <code>{original.revision}</code>
            </p>
          )}
          {editing && (
            <>
              <editor.Field name="recipe">
                {(field) => (
                  <div className="flex min-w-0 flex-col gap-2">
                    {!original && (
                      <>
                        <Segmented
                          label="Recipe template"
                          className="w-fit flex-wrap"
                          value={template}
                          options={[
                            { value: 'manual', label: 'Manual' },
                            { value: 'issue', label: 'Issue event' },
                            { value: 'schedule', label: 'Scheduled' },
                            { value: 'review', label: 'GitHub review' },
                          ]}
                          disabled={busy || field.state.value !== example}
                          onChange={(next) => {
                            setTemplate(next);
                            field.handleChange(starter(next));
                          }}
                        />
                        {field.state.value !== example && (
                          <span className="text-muted-foreground text-xs">
                            Templates are locked to preserve your edits.
                          </span>
                        )}
                      </>
                    )}
                    <label htmlFor="recipe" className="font-medium">
                      Recipe
                    </label>
                    <Textarea
                      id="recipe"
                      spellCheck={false}
                      className="field-sizing-fixed h-[36dvh] font-mono text-xs leading-5"
                      value={field.state.value}
                      disabled={busy}
                      aria-invalid={!field.state.meta.isValid}
                      onBlur={field.handleBlur}
                      onChange={(e) => field.handleChange(e.target.value)}
                    />
                    {field.state.meta.errors[0] && (
                      <p className="text-danger-ink" role="alert">
                        {field.state.meta.errors[0].message}
                      </p>
                    )}
                    <p className="text-muted-foreground text-xs">
                      Use <code>on.source</code> and <code>on.filters</code> to match events. Map payload fields in{' '}
                      <code>on.inputs</code> and connector data in <code>on.context</code>.
                    </p>
                  </div>
                )}
              </editor.Field>
              <editor.Subscribe selector={(state) => state.values.recipe}>
                {(source) => {
                  const trigger = readRecipe(source).data?.on?.source;
                  return trigger ? (
                    <div className="bg-muted/50 grid gap-2 rounded-lg border p-3">
                      <span className="text-muted-foreground text-xs wrap-anywhere">
                        Event source <code>{trigger}</code>
                      </span>
                      {trigger === 'scheduler.occurrence' && (
                        <p className="text-muted-foreground text-xs">
                          Set the timing in Scheduler. An operator must link the schedule ID to this workflow name on
                          the workflow server before automatic runs can start.
                        </p>
                      )}
                      <editor.Field name="enabled">
                        {(field) => (
                          <label className="flex items-center gap-2">
                            <input
                              type="checkbox"
                              checked={field.state.value}
                              disabled={busy}
                              onChange={(e) => field.handleChange(e.target.checked)}
                            />{' '}
                            Enable automatic event starts
                          </label>
                        )}
                      </editor.Field>
                    </div>
                  ) : (
                    <p className="text-muted-foreground text-xs">
                      Manual runs only. Add an event source to enable automatic starts.
                    </p>
                  );
                }}
              </editor.Subscribe>
            </>
          )}
          {running && (
            <start.Field name="inputs">
              {(field) => (
                <div className="flex flex-col gap-2">
                  <label htmlFor="inputs" className="font-medium">
                    Inputs (JSON)
                  </label>
                  {inputs.includes && (
                    <p className="text-muted-foreground text-xs">
                      Add any inputs declared by included recipes. The server checks the full set when you start the
                      run.
                    </p>
                  )}
                  <Textarea
                    id="inputs"
                    className="max-h-72 font-mono"
                    spellCheck={false}
                    value={field.state.value}
                    disabled={busy}
                    onChange={(e) => field.handleChange(e.target.value)}
                    aria-invalid={!field.state.meta.isValid}
                  />
                  {field.state.meta.errors[0] && (
                    <p className="text-danger-ink" role="alert">
                      {field.state.meta.errors[0].message}
                    </p>
                  )}
                </div>
              )}
            </start.Field>
          )}
          <Failure error={change.error} />
          <DialogFooter>
            <Button type="button" variant="ghost" disabled={busy} onClick={close}>
              Cancel
            </Button>
            <Button type="submit" disabled={busy} variant={deleting ? 'danger' : 'default'}>
              {busy ? 'Working…' : action}
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}
