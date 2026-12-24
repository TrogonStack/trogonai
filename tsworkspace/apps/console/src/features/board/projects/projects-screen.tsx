import { useQueryClient } from '@tanstack/react-query';
import { RefreshCwIcon } from 'lucide-react';
import { useState } from 'react';

import { FaultAlert } from '@/components/fault-alert';
import { NativeSelect } from '@/components/field';
import { PageHeader } from '@/components/page-header';
import { Button } from '@/components/ui/button';
import { Skeleton } from '@/components/ui/skeleton';

import { boardKeys } from '../query-keys';
import { projectErrorMessage } from './model';
import { NewProject, ProjectPanel } from './project-panel';
import { useProjectQuery, useProjectWorkflowSteps, useProjectsQuery } from './queries';

export function ProjectsScreen({ boardId }: { boardId: string }) {
  const queryClient = useQueryClient();
  const list = useProjectsQuery(boardId);
  const steps = useProjectWorkflowSteps(boardId);
  const [selected, setSelected] = useState<string>();
  const [creating, setCreating] = useState(false);
  const projects = list.data ?? [];
  const listed = projects.find((project) => project.id === selected) ?? projects[0];
  const showCreate = creating || (list.isSuccess && projects.length === 0);
  const activeId = showCreate ? undefined : listed?.id;
  const detail = useProjectQuery(boardId, activeId);
  const project = detail.data ?? listed;

  const refresh = () => queryClient.invalidateQueries({ queryKey: boardKeys.slice(boardId, 'projects') });

  const body = () => {
    if (list.isError)
      return <FaultAlert error={new Error(projectErrorMessage(list.error))} title="Could not load projects" />;
    if (list.isPending) {
      return (
        <div role="status" aria-label="Loading projects" className="flex flex-col gap-2">
          <Skeleton className="h-6 w-64" />
          <Skeleton className="h-24 w-full" />
          <span className="sr-only">Loading projects…</span>
        </div>
      );
    }
    if (showCreate) {
      return (
        <NewProject
          key="new"
          boardId={boardId}
          onCreated={(created) => {
            setSelected(created.id);
            setCreating(false);
          }}
        />
      );
    }
    if (detail.isError) {
      return <FaultAlert error={new Error(projectErrorMessage(detail.error))} title="Could not load the project" />;
    }
    if (!project) return null;
    return <ProjectPanel key={project.id} boardId={boardId} project={project} steps={steps.data ?? []} />;
  };

  return (
    <div className="flex flex-col gap-6">
      <PageHeader
        eyebrow="Board"
        title="Projects"
        actions={
          <>
            <Button type="button" variant="outline" onClick={() => void refresh()}>
              <RefreshCwIcon aria-hidden="true" />
              Refresh
            </Button>
            <Button type="button" onClick={() => setCreating(true)}>
              New project
            </Button>
          </>
        }
      />
      {list.isSuccess && projects.length > 0 ? (
        <div className="max-w-sm">
          <NativeSelect
            label="Project"
            value={showCreate ? '' : (listed?.id ?? '')}
            options={[
              ...(showCreate ? [{ value: '', label: 'New project' }] : []),
              ...projects.map((item) => ({ value: item.id, label: item.name })),
            ]}
            onChange={(id) => {
              if (id === '') return;
              setCreating(false);
              setSelected(id);
            }}
          />
        </div>
      ) : null}
      {body()}
    </div>
  );
}
