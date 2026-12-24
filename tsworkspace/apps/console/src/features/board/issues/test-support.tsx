import { create } from '@bufbuild/protobuf';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { render } from '@testing-library/react';
import { board } from '@trogonai/proto';
import type { ReactElement } from 'react';

import type { BoardClient } from '../client';
import { BoardClientProvider } from '../context';

export type FakeClient = Partial<Record<keyof BoardClient, (...args: any[]) => unknown>>;

export function renderWithClient(ui: ReactElement, client: FakeClient) {
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false }, mutations: { retry: false } } });
  return render(
    <QueryClientProvider client={queryClient}>
      <BoardClientProvider client={client as unknown as BoardClient}>{ui}</BoardClientProvider>
    </QueryClientProvider>,
  );
}

export const step = (id: string, name: string, baseStatus: number, position: number, defaultForBase = true) =>
  create(board.BoardWorkflowStepSchema, { id, name, baseStatus, position, defaultForBase });

export const workflow = (steps = defaultSteps()) => create(board.BoardWorkflowSchema, { revision: 1n, steps });

export function defaultSteps() {
  return [
    step('s-backlog', 'Backlog', board.IssueStatus.BACKLOG, 0),
    step('s-todo', 'Todo', board.IssueStatus.TODO, 1),
    step('s-progress', 'In progress', board.IssueStatus.IN_PROGRESS, 2),
    step('s-review', 'In review', board.IssueStatus.IN_REVIEW, 3),
    step('s-done', 'Done', board.IssueStatus.DONE, 4),
    step('s-np', 'Not planned', board.IssueStatus.NOT_PLANNED, 5),
    step('s-dup', 'Duplicate', board.IssueStatus.DUPLICATE, 6),
  ];
}

export const issue = (
  number: bigint,
  title: string,
  rest: Parameters<typeof create<typeof board.IssueSchema>>[1] = {},
) =>
  create(board.IssueSchema, {
    id: `iss-${number}`,
    threadId: `thr-${number}`,
    number,
    revision: 3n,
    title,
    status: board.IssueStatus.TODO,
    state: board.IssueState.OPEN,
    workflowStepId: 's-todo',
    ...rest,
  });

export function repositoryBoard(issues: readonly board.Issue[], next?: string) {
  return create(board.RepositoryBoardSchema, {
    workflowColumns: defaultSteps().map((s) =>
      create(board.WorkflowColumnSchema, {
        step: s,
        issues: issues.filter((i) => i.workflowStepId === s.id),
        total: BigInt(issues.filter((i) => i.workflowStepId === s.id).length),
      }),
    ),
    nextPageToken: next,
  });
}

export const defId = {
  defect: 'def_00000000000000000000000001',
  feature: 'def_00000000000000000000000002',
  platforms: 'def_00000000000000000000000003',
  target: 'def_00000000000000000000000004',
  urgency: 'def_00000000000000000000000005',
  tags: 'def_00000000000000000000000006',
  releaseTargets: 'def_00000000000000000000000007',
  owner: 'def_00000000000000000000000008',
  estimate: 'def_00000000000000000000000009',
  severity: 'def_00000000000000000000000010',
  task: 'def_00000000000000000000000011',
  area: 'def_00000000000000000000000012',
  points: 'def_00000000000000000000000013',
  note: 'def_00000000000000000000000014',
  incident: 'def_00000000000000000000000015',
} as const;

export const optId = {
  linux: 'opt_00000000000000000000000001',
  mac: 'opt_00000000000000000000000002',
  unused: 'opt_00000000000000000000000003',
  urgent: 'opt_00000000000000000000000004',
  web: 'opt_00000000000000000000000005',
  ios: 'opt_00000000000000000000000006',
  retired: 'opt_00000000000000000000000007',
  bsd: 'opt_00000000000000000000000008',
  unavailable: 'opt_00000000000000000000000009',
  ui: 'opt_00000000000000000000000010',
} as const;

export const definitions = () =>
  create(board.TenantIssueDefinitionsSchema, {
    entries: [
      { id: defId.defect, name: 'Bug', definition: { case: 'issueType', value: {} } },
      { id: defId.feature, name: 'Feature', definition: { case: 'issueType', value: {} } },
      {
        id: defId.urgency,
        name: 'Urgency',
        definition: {
          case: 'field',
          value: {
            pinnedTypeIds: [defId.defect],
            kind: {
              case: 'singleSelect',
              value: { options: [{ id: optId.urgent, name: 'High', description: 'Act today' }] },
            },
          },
        },
      },
      {
        id: defId.platforms,
        name: 'Platforms',
        definition: {
          case: 'field',
          value: {
            pinnedTypeIds: [defId.defect],
            kind: {
              case: 'multiSelect',
              value: {
                options: [
                  { id: optId.linux, name: 'Linux' },
                  { id: optId.mac, name: 'macOS' },
                  { id: optId.unused, name: 'Private platform' },
                ],
              },
            },
          },
        },
      },
      {
        id: defId.target,
        name: 'Target date',
        definition: { case: 'field', value: { pinnedTypeIds: [defId.feature], kind: { case: 'date', value: {} } } },
      },
    ],
  });
