import { useQuery, useQueryClient } from '@tanstack/react-query';
import {
  CalendarClockIcon,
  GitPullRequestIcon,
  PencilIcon,
  PlayIcon,
  PlusIcon,
  RefreshCwIcon,
  Trash2Icon,
  WorkflowIcon,
  ZapIcon,
} from 'lucide-react';
import { useMemo, useState } from 'react';

import { PageHeader } from '@/components/page-header';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';

import type { Workflow, WorkflowClient } from './client';
import { Failure, Status } from './common';
import { WorkflowDialog, type Operation } from './editor';
import { History } from './history';
import { readRecipe } from './recipes';

function RecipeCard({
  workflow,
  open,
  history,
}: {
  workflow: Workflow;
  open: (operation: Operation) => void;
  history: () => void;
}) {
  const { data: recipe, manual, error } = useMemo(() => readRecipe(workflow.recipe), [workflow.recipe]);
  const source = recipe?.on?.source;
  const Icon =
    source === 'scheduler.occurrence'
      ? CalendarClockIcon
      : source === 'github.pull_request'
        ? GitPullRequestIcon
        : source
          ? ZapIcon
          : WorkflowIcon;
  return (
    <li className="bg-card flex min-w-0 flex-col gap-4 rounded-xl border p-4 shadow-xs">
      <div className="flex items-center gap-2">
        <span className="bg-muted flex size-8 shrink-0 items-center justify-center rounded-lg">
          <Icon className="size-4" aria-hidden />
        </span>
        <h3 className="min-w-0 flex-1 text-sm font-semibold wrap-anywhere">{workflow.name}</h3>
        {recipe && <Status value={!source ? 'manual' : workflow.enabled ? 'enabled' : 'disabled'} />}
      </div>
      <div className="text-muted-foreground flex flex-wrap items-center gap-x-2 gap-y-1 text-xs">
        {error && (
          <p role="alert" className="text-danger-ink wrap-anywhere">
            Edit the recipe before starting a run. {error}
          </p>
        )}
        {recipe && (
          <>
            <code className="wrap-anywhere">{source ?? 'Manual start'}</code>
            <span>
              · {recipe.steps.length} {recipe.steps.length === 1 ? 'step' : 'steps'}
            </span>
          </>
        )}
        <span title={workflow.revision} className="font-mono">
          · {workflow.revision.slice(0, 10)}
        </span>
      </div>
      <div className="flex flex-1 flex-wrap items-end gap-1">
        <Button
          size="sm"
          variant="outline"
          disabled={!manual}
          onClick={() => manual && open({ kind: 'start', workflow, inputs: manual })}
        >
          <PlayIcon /> Run
        </Button>
        <Button size="sm" variant="ghost" onClick={history}>
          History
        </Button>
        {source && (
          <Button size="sm" variant="ghost" onClick={() => open({ kind: 'toggle', workflow })}>
            {workflow.enabled ? 'Disable' : 'Enable'}
          </Button>
        )}
        <div className="flex flex-1 justify-end">
          <Button
            size="icon-sm"
            variant="ghost"
            aria-label={'Edit ' + workflow.name}
            onClick={() => open({ kind: 'edit', workflow })}
          >
            <PencilIcon />
          </Button>
          <Button
            size="icon-sm"
            variant="ghost"
            aria-label={'Delete ' + workflow.name}
            onClick={() => open({ kind: 'delete', workflow })}
          >
            <Trash2Icon />
          </Button>
        </div>
      </div>
    </li>
  );
}

export function Workflows({ client }: { client: WorkflowClient }) {
  const queries = useQueryClient();
  const [operation, setOperation] = useState<Operation>();
  const [search, setSearch] = useState('');
  const [selection, select] = useState<{ workflow: string; id?: string }>({ workflow: '' });
  const catalog = useQuery({
    queryKey: ['workflows', 'catalog'],
    queryFn: async ({ signal }) => (await client.listWorkflows({}, { signal })).workflows,
  });
  const visible = catalog.data?.filter((w) => w.name.toLowerCase().includes(search.trim().toLowerCase()));
  return (
    <div className="flex min-w-0 flex-col gap-7">
      <PageHeader
        eyebrow="Automation"
        title="Workflows"
        description="Manage recipes, start runs and review decisions."
        actions={
          <>
            <Button variant="outline" onClick={() => void queries.invalidateQueries({ queryKey: ['workflows'] })}>
              <RefreshCwIcon /> Refresh
            </Button>
            <Button onClick={() => setOperation({ kind: 'create' })}>
              <PlusIcon /> New workflow
            </Button>
          </>
        }
      />
      <section aria-labelledby="recipes" className="flex flex-col gap-3">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <h2 id="recipes" className="text-base font-semibold">
            Recipes <span className="text-muted-foreground font-mono text-xs">{catalog.data?.length}</span>
          </h2>
          {!!catalog.data?.length && (
            <Input
              type="search"
              aria-label="Filter recipes"
              className="max-w-56"
              value={search}
              placeholder="Filter by name…"
              onChange={(e) => setSearch(e.target.value)}
            />
          )}
        </div>
        {catalog.isPending && <p role="status">Loading recipes…</p>}
        <Failure error={catalog.error} retry={() => void catalog.refetch()} />
        {visible?.length === 0 && (
          <div className="text-muted-foreground flex flex-col items-center gap-2 rounded-xl border border-dashed p-8 text-center text-sm">
            <WorkflowIcon className="size-6" aria-hidden />
            {catalog.data?.length
              ? 'No matching recipes.'
              : 'Create a workflow from a template or paste a YAML or JSON recipe.'}
          </div>
        )}
        <ul className="grid gap-3 md:grid-cols-2 lg:grid-cols-3">
          {visible?.map((workflow) => (
            <RecipeCard
              key={workflow.name}
              workflow={workflow}
              open={setOperation}
              history={() => {
                select({ workflow: workflow.name });
                document.getElementById('history')?.focus();
              }}
            />
          ))}
        </ul>
      </section>
      <History client={client} filter={selection.workflow} selected={selection.id} select={select} />
      {operation && (
        <WorkflowDialog
          operation={operation}
          client={client}
          close={() => setOperation(undefined)}
          started={(workflow, id) => select({ workflow, id })}
        />
      )}
    </div>
  );
}
