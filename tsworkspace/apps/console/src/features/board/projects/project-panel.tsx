import { Link } from '@tanstack/react-router';
import type { board } from '@trogonai/proto';
import { useState } from 'react';

import { FaultAlert } from '@/components/fault-alert';
import { Button } from '@/components/ui/button';

import { Disclosure } from './fields';
import {
  HealthForm,
  LifecycleForm,
  LinkIssueForm,
  MilestoneForm,
  PlanForm,
  type HealthValues,
  type LinkValues,
  type MilestoneValues,
  type PlanValues,
} from './forms';
import {
  healthText,
  lifecycleLabels,
  memberStatus,
  newIdentifier,
  newProjectId,
  progressText,
  projectErrorMessage,
  timelineItems,
  today,
  type Lifecycle,
} from './model';
import { useChangeProject, useCreateProject, type ProjectAction } from './queries';

const optional = (value: string) => (value === '' ? undefined : value);

export function ProjectPanel({
  boardId,
  project,
  steps,
}: {
  boardId: string;
  project: board.BoardProject;
  steps: readonly board.BoardWorkflowStep[];
}) {
  const change = useChangeProject(boardId);
  const run = (action: ProjectAction, onSuccess?: () => void) => change.mutate({ project, action }, { onSuccess });
  // Any saved change remounts the forms, so the health update id lives here and only a posted update
  // replaces it. Retrying after a lost reply then reuses the id Board may already have recorded.
  const [healthUpdateId, setHealthUpdateId] = useState(newIdentifier);
  const latest = project.healthUpdates.find((update) => update.id === project.latestHealthUpdateId);
  const progress = progressText(project.progress);
  const timeline = timelineItems(project);
  // A saved change moves the revision, which remounts the forms with fresh defaults.
  const revision = String(project.revision);
  return (
    <div className="flex flex-col gap-5" inert={change.isPending}>
      {change.error ? <FaultAlert error={new Error(projectErrorMessage(change.error))} title="Could not save" /> : null}
      <section aria-label="Project summary" className="project-summary flex flex-col gap-2">
        <h2 className="text-lg font-semibold">{project.name}</h2>
        <p className="text-sm">{project.outcome}</p>
        <p className="text-muted-foreground text-[13px]">
          {lifecycleLabels[project.lifecycle as Lifecycle] ?? project.lifecycle} · Lead {project.leadId}
        </p>
        <strong className="micro text-muted-foreground">Visible issues only</strong>
        {progress === undefined ? (
          <p className="text-[13px]">No eligible issues</p>
        ) : (
          <>
            <p className="text-[13px]">{progress}</p>
            <progress
              className="h-2 w-full max-w-sm"
              max={100}
              value={project.progress?.percentCompleted}
              aria-label="Visible issue progress"
            />
          </>
        )}
        <p className="text-[13px]">{latest ? healthText(latest) : 'No health update'}</p>
      </section>
      {project.canEdit ? (
        <div className="flex flex-col gap-3">
          <Disclosure summary="Edit project">
            <PlanForm
              key={revision}
              label="Save plan"
              initial={{
                name: project.name,
                leadId: project.leadId,
                outcome: project.outcome,
                startDate: project.startDate ?? '',
                targetDate: project.targetDate ?? '',
              }}
              onSubmit={(values: PlanValues) =>
                run({
                  case: 'details',
                  value: {
                    name: values.name,
                    leadId: values.leadId,
                    outcome: values.outcome,
                    startDate: values.startDate,
                    targetDate: values.targetDate,
                  },
                })
              }
            />
            <LifecycleForm
              key={revision}
              initial={project.lifecycle as Lifecycle}
              onSubmit={(lifecycle) => run({ case: 'lifecycle', value: lifecycle })}
            />
          </Disclosure>
          <Disclosure summary="New health update">
            <HealthForm
              key={revision}
              today={today()}
              updateId={healthUpdateId}
              onSubmit={(values: HealthValues, id) =>
                run({ case: 'healthUpdate', value: { id, ...values } }, () => setHealthUpdateId(newIdentifier()))
              }
            />
          </Disclosure>
        </div>
      ) : null}
      {project.healthUpdates.length > 0 ? (
        <Disclosure summary="Health history">
          {project.healthUpdates
            .slice()
            .reverse()
            .map((update) => (
              <p key={update.id} className="text-[13px]">
                {healthText(update)}
              </p>
            ))}
        </Disclosure>
      ) : null}
      <section aria-label="Timeline" className="flex flex-col gap-2">
        <h3 className="text-sm font-semibold">Timeline</h3>
        {timeline.length === 0 ? (
          <p className="text-muted-foreground text-[13px]">No dates planned</p>
        ) : (
          <ol className="flex flex-col gap-2 text-[13px]">
            {timeline.map((item, index) => (
              <li key={`${item.date}-${item.title}-${index}`} className="flex flex-col gap-2">
                <span>{`${item.date} · ${item.title}`}</span>
                {item.milestone && project.canEdit ? (
                  <Disclosure summary="Edit milestone">
                    <MilestoneForm
                      key={revision}
                      label="Save milestone"
                      initial={{ id: item.milestone.id, name: item.milestone.name, date: item.milestone.date }}
                      onSubmit={(values: MilestoneValues, id) =>
                        run({
                          case: 'saveMilestone',
                          value: { id, position: item.milestone!.position, ...values },
                        })
                      }
                    />
                    <Button
                      type="button"
                      variant="outline"
                      className="self-start"
                      onClick={() => run({ case: 'removeMilestone', value: item.milestone!.id })}
                    >
                      Remove milestone
                    </Button>
                  </Disclosure>
                ) : null}
              </li>
            ))}
          </ol>
        )}
        {project.canEdit ? (
          <Disclosure summary="New milestone">
            <MilestoneForm
              key={revision}
              label="Add milestone"
              onSubmit={(values, id) =>
                run({ case: 'saveMilestone', value: { id, position: project.milestones.length, ...values } })
              }
            />
          </Disclosure>
        ) : null}
      </section>
      <section aria-label="Linked issues" className="flex flex-col gap-2">
        <h3 className="text-sm font-semibold">Linked issues</h3>
        {project.members.length === 0 ? (
          <p className="text-muted-foreground text-[13px]">No visible issues</p>
        ) : (
          <ul className="flex flex-col gap-1.5">
            {project.members.map((member) => (
              <li key={`${member.boardId}/${member.issueId}`} className="flex flex-wrap items-center gap-3 text-[13px]">
                <Link
                  to="/boards/$boardId/issues"
                  params={{ boardId: member.boardId }}
                  className="member-link text-primary-ink font-medium underline-offset-4 hover:underline"
                >
                  {`#${member.number} ${member.title}`}
                </Link>
                <span>{memberStatus(member, steps)}</span>
                <small className="text-muted-foreground">{member.boardId}</small>
                {project.canEdit ? (
                  <Button
                    type="button"
                    variant="outline"
                    size="sm"
                    onClick={() => run({ case: 'unlink', value: { boardId: member.boardId, issueId: member.issueId } })}
                  >
                    Unlink
                  </Button>
                ) : null}
              </li>
            ))}
          </ul>
        )}
        {project.canEdit ? (
          <LinkIssueForm
            key={revision}
            boardId={boardId}
            onSubmit={(values: LinkValues) =>
              run({
                case: 'link',
                value: {
                  issues: [
                    {
                      boardId: values.boardId,
                      issueId: values.issueId,
                      plannedStartDate: optional(values.plannedStartDate),
                      plannedTargetDate: optional(values.plannedTargetDate),
                    },
                  ],
                },
              })
            }
          />
        ) : null}
      </section>
    </div>
  );
}

export function NewProject({
  boardId,
  onCreated,
}: {
  boardId: string;
  onCreated: (project: board.BoardProject) => void;
}) {
  const create = useCreateProject(boardId);
  // The id is fixed for the life of the form so retrying a failed creation stays idempotent.
  const [projectId] = useState(newProjectId);
  return (
    <section aria-label="New project" className="flex max-w-xl flex-col gap-3" inert={create.isPending}>
      <h2 className="text-lg font-semibold">New project</h2>
      {create.error ? (
        <FaultAlert error={new Error(projectErrorMessage(create.error))} title="Could not create" />
      ) : null}
      <PlanForm
        label="Create project"
        onSubmit={(values) =>
          create.mutate(
            {
              projectId,
              name: values.name,
              leadId: values.leadId,
              outcome: values.outcome,
              startDate: optional(values.startDate),
              targetDate: optional(values.targetDate),
            },
            { onSuccess: onCreated },
          )
        }
      />
    </section>
  );
}
