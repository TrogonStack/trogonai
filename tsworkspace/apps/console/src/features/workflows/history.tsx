import { useForm } from '@tanstack/react-form';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { ChevronRightIcon, CircleDotIcon, HistoryIcon } from 'lucide-react';
import { useState } from 'react';
import { z } from 'zod';

import { Button } from '@/components/ui/button';
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog';
import { Textarea } from '@/components/ui/textarea';

import type { Run, WorkflowClient } from './client';
import { codeStyle, Failure, Status } from './common';

const labels = {
  pause: 'Pause',
  resume: 'Resume',
  approve: 'Approve',
  reject: 'Reject',
  respond: 'Respond',
  publish: 'Approve and publish',
};
type Action = keyof typeof labels;
function actions(run: Run): Action[] {
  if (!run.decisionRevision) return [];
  switch (run.status) {
    case 'queued':
    case 'running':
      return ['pause'];
    case 'failed':
    case 'paused':
      return ['resume'];
    case 'approval':
      return ['approve', 'reject'];
    case 'publication':
      return ['publish', 'reject'];
    case 'waiting':
      return ['respond'];
    default:
      return [];
  }
}

function Controls({ run, client }: { run: Run; client: WorkflowClient }) {
  const queries = useQueryClient();
  const [action, setAction] = useState<Action>();
  const control = useMutation({
    mutationFn: async ({ action, value }: { action: Action; value: string }) => {
      const result = await client.controlRun({ id: run.id, revision: run.decisionRevision, action, value });
      if (result.run?.id !== run.id) throw new Error('Refresh to verify the run state.');
      return result.run;
    },
    onSuccess: (updated) => {
      setAction(undefined);
      queries.setQueryData(['workflows', 'run', run.id], updated);
    },
    onSettled: () => queries.invalidateQueries({ queryKey: ['workflows'] }),
  });
  const response = useForm({
    defaultValues: { value: '' },
    validators: { onSubmit: z.object({ value: z.string().trim().min(1, 'Enter a response.') }) },
    onSubmit: ({ value }) => control.mutate({ action: 'respond', value: value.value }),
  });
  const options = actions(run);
  if (!options.length)
    return run.status === 'waiting' ? <p className="text-muted-foreground">Waiting for an external signal.</p> : null;
  return (
    <div className="flex flex-wrap gap-2">
      {options.map((choice) => (
        <Button
          key={choice}
          variant={choice === 'reject' ? 'destructive' : 'default'}
          onClick={() => {
            control.reset();
            setAction(choice);
          }}
        >
          {labels[choice]}
        </Button>
      ))}
      {action && (
        <Dialog
          open
          onOpenChange={(open) => {
            if (!open && !control.isPending) setAction(undefined);
          }}
        >
          <DialogContent className="max-h-[90dvh] overflow-y-auto sm:max-w-xl" showCloseButton={!control.isPending}>
            <DialogHeader>
              <DialogTitle>
                {labels[action]} {action === 'publish' ? 'review' : 'run'}?
              </DialogTitle>
              <DialogDescription className="wrap-anywhere">
                {run.workflow} · {run.id}
              </DialogDescription>
            </DialogHeader>
            <div className="grid min-w-0 gap-2 wrap-anywhere">
              {run.subject && <strong>{run.subject}</strong>}
              <p>
                Decision revision <code>{run.decisionRevision}</code>
              </p>
              {run.status === 'failed' && (
                <p className="text-warning-ink">Check the failure and reconcile uncertain sessions before resuming.</p>
              )}
              {action === 'publish' && (
                <p className="text-warning-ink">
                  This posts the review externally. Verify the destination, revision and exact text before publishing.
                </p>
              )}
              {(action === 'publish' || action === 'approve') && run.output && (
                <pre className={codeStyle}>{run.output}</pre>
              )}
              {run.status === 'failed' && (
                <p className="text-warning-ink">Check the failure and reconcile uncertain sessions before resuming.</p>
              )}
              {action === 'publish' && (!run.subject || !run.output.trim()) && (
                <p role="alert">The review destination or text is missing. Refresh the run before publishing.</p>
              )}
              {action === 'respond' && (
                <response.Field name="value">
                  {(field) => (
                    <label className="grid gap-2">
                      Response
                      <Textarea
                        value={field.state.value}
                        onChange={(e) => field.handleChange(e.target.value)}
                        disabled={control.isPending}
                      />
                      {field.state.meta.errors[0] && <span role="alert">{field.state.meta.errors[0].message}</span>}
                    </label>
                  )}
                </response.Field>
              )}
              <Failure error={control.error} />
            </div>
            <DialogFooter>
              <Button variant="ghost" disabled={control.isPending} onClick={() => setAction(undefined)}>
                Cancel
              </Button>
              <Button
                variant={action === 'reject' ? 'danger' : 'default'}
                disabled={control.isPending || (action === 'publish' && (!run.subject || !run.output.trim()))}
                onClick={() =>
                  action === 'respond' ? void response.handleSubmit() : control.mutate({ action, value: '' })
                }
              >
                {control.isPending ? 'Submitting…' : 'Confirm ' + labels[action].toLowerCase()}
              </Button>
            </DialogFooter>
          </DialogContent>
        </Dialog>
      )}
    </div>
  );
}

const active = (run: Run) => ['queued', 'running', 'waiting', 'approval', 'publication', 'paused'].includes(run.status);

function Inspector({ id, client }: { id: string; client: WorkflowClient }) {
  const detail = useQuery({
    queryKey: ['workflows', 'run', id],
    queryFn: async ({ signal }) => {
      const { run } = await client.getRun({ id }, { signal });
      if (run?.id !== id) throw new Error('The requested run is unavailable.');
      return run;
    },
    refetchInterval: (q) => (q.state.data && active(q.state.data) ? 5000 : false),
  });
  if (detail.isPending) return <p role="status">Loading run…</p>;
  if (detail.isError) return <Failure error={detail.error} retry={() => void detail.refetch()} />;
  const run = detail.data;
  return (
    <article className="flex min-w-0 flex-col gap-4 text-sm wrap-anywhere">
      <div className="flex flex-col gap-1">
        <div className="flex flex-wrap items-center gap-2">
          <h3 className="font-semibold">{run.workflow}</h3>
          <Status value={run.status} />
        </div>
        <p className="text-muted-foreground font-mono text-xs">Run {run.id}</p>
        <p className="text-muted-foreground font-mono text-xs">Recipe {run.revision}</p>
        <time dateTime={run.createdAt} className="text-muted-foreground text-xs">
          {run.createdAt}
        </time>
      </div>
      {run.subject && <p className="font-medium">{run.subject}</p>}
      {run.error && (
        <p className="bg-danger-soft text-danger-ink rounded-md p-3 whitespace-pre-wrap" role="alert">
          {run.error}
        </p>
      )}
      {run.output && (
        <div className="grid min-w-0 gap-2">
          <h4 className="micro">{run.status === 'publication' ? 'Private review' : 'Output'}</h4>
          <pre className={codeStyle}>{run.output}</pre>
        </div>
      )}
      <Controls
        key={JSON.stringify([
          run.id,
          run.status,
          run.decisionRevision,
          run.subject,
          run.status === 'publication' ? run.output : undefined,
        ])}
        run={run}
        client={client}
      />
      {run.steps.length > 0 && (
        <div className="grid min-w-0 gap-2">
          <h4 className="micro">Steps</h4>
          <ol className="divide-y rounded-lg border">
            {run.steps.map((step, i) => (
              <li key={step.key} className="p-3">
                <details>
                  <summary className="cursor-pointer">
                    <span className="text-muted-foreground font-mono text-xs">{i + 1} </span>
                    {step.key} <Status value={step.status} />
                  </summary>
                  <div className="grid gap-2 pt-2">
                    {step.sessionId && <code className="text-muted-foreground text-xs">Session {step.sessionId}</code>}
                    <pre className={codeStyle}>{step.output || 'No step output.'}</pre>
                  </div>
                </details>
              </li>
            ))}
          </ol>
        </div>
      )}
    </article>
  );
}

export function History({
  client,
  filter,
  selected,
  select,
}: {
  client: WorkflowClient;
  filter: string;
  selected?: string;
  select: (value: { workflow: string; id?: string }) => void;
}) {
  const history = useQuery({
    queryKey: ['workflows', 'history', filter],
    queryFn: async ({ signal }) =>
      (await client.listRuns({ workflow: filter }, { signal })).runs.sort(
        (a, b) => Date.parse(b.createdAt) - Date.parse(a.createdAt),
      ),
    refetchInterval: (q) => (q.state.data?.some(active) ? 5000 : 15000),
  });
  const id = selected ?? history.data?.[0]?.id;
  return (
    <section aria-labelledby="history" className="flex min-w-0 flex-col gap-3">
      <div className="flex flex-wrap items-center gap-2">
        <h2 id="history" tabIndex={-1} className="scroll-mt-24 text-base font-semibold wrap-anywhere">
          Run history {filter && '· ' + filter}
        </h2>
        {filter && (
          <Button size="sm" variant="outline" onClick={() => select({ workflow: '' })}>
            All workflows
          </Button>
        )}
      </div>
      <Failure error={history.error} retry={() => void history.refetch()} />
      {history.isPending && <p role="status">Loading history…</p>}
      {!id && history.isSuccess && (
        <p className="text-muted-foreground flex items-center justify-center gap-2 rounded-xl border p-8 text-sm">
          <HistoryIcon className="size-4" />
          No runs yet.
        </p>
      )}
      {id && (
        <div className="bg-card grid min-w-0 rounded-xl border shadow-xs md:grid-cols-[minmax(16rem,1fr)_2fr]">
          <ul className="max-h-64 min-w-0 divide-y overflow-auto border-b md:max-h-[38rem] md:border-r md:border-b-0">
            {history.data?.map((run) => (
              <li key={run.id}>
                <button
                  type="button"
                  aria-pressed={run.id === id}
                  onClick={() => select({ workflow: filter, id: run.id })}
                  className="hover:bg-muted/70 aria-pressed:bg-success-soft flex w-full cursor-pointer flex-col gap-1 p-3 text-left text-sm focus-visible:outline-offset-[-3px]"
                >
                  <span className="flex w-full items-center gap-2">
                    <CircleDotIcon className="size-3 shrink-0" aria-hidden />
                    <span className="flex-1 truncate font-medium">{run.workflow}</span>
                    <Status value={run.status} />
                    <ChevronRightIcon className="size-3 shrink-0" aria-hidden />
                  </span>
                  <span className="text-muted-foreground max-w-full truncate font-mono text-xs">{run.id}</span>
                  <time dateTime={run.createdAt} className="text-muted-foreground text-xs">
                    {new Date(run.createdAt).toLocaleString()}
                  </time>
                </button>
              </li>
            ))}
          </ul>
          <div className="min-w-0 p-5">
            <Inspector key={id} id={id} client={client} />
          </div>
        </div>
      )}
    </section>
  );
}
