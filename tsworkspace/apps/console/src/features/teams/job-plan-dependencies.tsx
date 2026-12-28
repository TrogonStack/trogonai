import { useMemo, useState } from 'react';

import { Button } from '@/components/ui/button';
import { Label } from '@/components/ui/label';

import type { JobDependency, JobPanelDef, JobStepDef } from './job-client';

export function dependencyLabel(item: JobDependency) {
  return item.kind === 'step' ? `step:${item.stepId}` : `panel:${item.panelId}`;
}

export function dependencyEquals(left: JobDependency, right: JobDependency) {
  if (left.kind === 'step' && right.kind === 'step') return left.stepId === right.stepId;
  if (left.kind === 'panel' && right.kind === 'panel') return left.panelId === right.panelId;
  return false;
}

function live(item: JobDependency, stepIds: Set<string>, panelIds: Set<string>) {
  return item.kind === 'step' ? stepIds.has(item.stepId) : panelIds.has(item.panelId);
}

export function pruneDependsOn(
  dependsOn: JobDependency[],
  stepIds: Set<string>,
  panelIds: Set<string>,
): JobDependency[] {
  return dependsOn.filter((item) => live(item, stepIds, panelIds));
}

export function removePlanNode(
  steps: JobStepDef[],
  panels: JobPanelDef[],
  removed: JobDependency,
): { steps: JobStepDef[]; panels: JobPanelDef[] } {
  const nextSteps = removed.kind === 'step' ? steps.filter((step) => step.stepId !== removed.stepId) : steps;
  const nextPanels = removed.kind === 'panel' ? panels.filter((panel) => panel.panelId !== removed.panelId) : panels;
  const stepIds = new Set(nextSteps.map((step) => step.stepId));
  const panelIds = new Set(nextPanels.map((panel) => panel.panelId));
  return {
    steps: nextSteps.map((step) => ({
      ...step,
      dependsOn: pruneDependsOn(step.dependsOn, stepIds, panelIds),
    })),
    panels: nextPanels.map((panel) => ({
      ...panel,
      dependsOn: pruneDependsOn(panel.dependsOn, stepIds, panelIds),
    })),
  };
}

export function prerequisiteChoices(
  steps: JobStepDef[],
  panels: JobPanelDef[],
  exclude?: JobDependency,
): JobDependency[] {
  const choices: JobDependency[] = [
    ...steps.map((step) => ({ kind: 'step' as const, stepId: step.stepId })),
    ...panels.map((panel) => ({ kind: 'panel' as const, panelId: panel.panelId })),
  ];
  if (!exclude) return choices;
  // An edge to a dependent of this node would close a cycle.
  const dependents = new Map<string, string[]>();
  for (const node of [...steps, ...panels]) {
    const id = 'stepId' in node ? 'step:' + node.stepId : 'panel:' + node.panelId;
    for (const edge of node.dependsOn) {
      const key = dependencyLabel(edge);
      const targets = dependents.get(key) ?? [];
      targets.push(id);
      dependents.set(key, targets);
    }
  }
  const blocked = new Set([dependencyLabel(exclude)]);
  for (const id of blocked) {
    for (const dependent of dependents.get(id) ?? []) blocked.add(dependent);
  }
  return choices.filter((item) => !blocked.has(dependencyLabel(item)));
}

const selectStyle =
  'border-input bg-card focus-visible:ring-ring h-9 w-full min-w-[12rem] rounded-md border px-2 font-mono text-xs focus-visible:ring-2';

export function PlanDependencyEdges({
  listLabel,
  dependsOn,
  choices,
  disabled,
  onChange,
}: {
  listLabel: string;
  dependsOn: JobDependency[];
  choices: JobDependency[];
  disabled?: boolean;
  onChange: (next: JobDependency[]) => void;
}) {
  const available = useMemo(
    () => choices.filter((choice) => !dependsOn.some((item) => dependencyEquals(item, choice))),
    [choices, dependsOn],
  );
  const [draft, setDraft] = useState('');
  const selected = available.find((item) => dependencyLabel(item) === draft) ?? available[0];

  return (
    <div className="grid gap-2">
      {dependsOn.length ? (
        <ul className="flex flex-wrap gap-2" aria-label={listLabel}>
          {dependsOn.map((item) => (
            <li key={dependencyLabel(item)}>
              <Button
                type="button"
                size="sm"
                variant="secondary"
                disabled={disabled}
                onClick={() => onChange(dependsOn.filter((current) => !dependencyEquals(current, item)))}
              >
                Remove {dependencyLabel(item)}
              </Button>
            </li>
          ))}
        </ul>
      ) : (
        <p className="text-muted-foreground text-xs">No prerequisites.</p>
      )}
      {available.length ? (
        <div className="flex flex-wrap items-end gap-3">
          <Label className="grid min-w-[12rem] flex-1 gap-2 text-sm">
            Prerequisite
            <select
              aria-label={`${listLabel} prerequisite`}
              className={selectStyle}
              value={selected ? dependencyLabel(selected) : ''}
              disabled={disabled}
              onChange={(event) => setDraft(event.target.value)}
            >
              {available.map((item) => {
                const value = dependencyLabel(item);
                return (
                  <option key={value} value={value}>
                    {value}
                  </option>
                );
              })}
            </select>
          </Label>
          <Button
            type="button"
            variant="outline"
            disabled={!selected || disabled}
            onClick={() => {
              if (!selected) return;
              onChange([...dependsOn, selected]);
              setDraft('');
            }}
          >
            Add prerequisite
          </Button>
        </div>
      ) : null}
    </div>
  );
}
