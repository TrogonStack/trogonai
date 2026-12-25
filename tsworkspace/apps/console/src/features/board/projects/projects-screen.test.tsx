import { create, type MessageInitShape } from '@bufbuild/protobuf';
import { Code, ConnectError } from '@connectrpc/connect';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { RouterProvider, createMemoryHistory, createRootRoute, createRouter } from '@tanstack/react-router';
import { render, screen, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { board } from '@trogonai/proto';
import { describe, expect, it, vi } from 'vitest';

import type { BoardClient } from '../client';
import { BoardClientProvider } from '../context';
import { ProjectsScreen } from './projects-screen';

type Init = Omit<MessageInitShape<typeof board.BoardProjectSchema>, '$typeName'>;

const member = (
  number: bigint,
  title: string,
  extra: Omit<MessageInitShape<typeof board.ProjectMemberSchema>, '$typeName'> = {},
) =>
  create(board.ProjectMemberSchema, {
    boardId: 'brd-1',
    issueId: `iss-${number}`,
    number,
    title,
    status: board.IssueStatus.TODO,
    ...extra,
  });

function project(init: Init = {}) {
  return create(board.BoardProjectSchema, {
    id: 'bpr-1',
    homeBoardId: 'brd-1',
    revision: 3n,
    name: 'Billing reliability',
    outcome: 'No missed invoices',
    leadId: 'owner',
    startDate: '2026-01-01',
    targetDate: '2026-04-01',
    lifecycle: 'active',
    canEdit: true,
    milestones: [{ id: 'm1', name: 'Review', date: '2026-02-15', position: 0 }],
    healthUpdates: [
      {
        id: 'h1',
        author: 'owner',
        health: 'at_risk',
        explanation: 'Review pending',
        occurredOn: '2026-02-03',
        createdAtMs: 1n,
      },
    ],
    latestHealthUpdateId: 'h1',
    members: [
      member(1n, 'Fix billing', { plannedTargetDate: '2026-03-01' }),
      member(2n, 'Ship invoices', { status: board.IssueStatus.DONE }),
    ],
    progress: {
      calculationScope: 'visible',
      visibleMembers: 2,
      eligibleMembers: 2,
      completedMembers: 1,
      percentCompleted: 50,
    },
    ...init,
  });
}

interface Fakes {
  listBoardProjects: ReturnType<typeof vi.fn>;
  getBoardProject: ReturnType<typeof vi.fn>;
  createBoardProject: ReturnType<typeof vi.fn>;
  changeBoardProject: ReturnType<typeof vi.fn>;
  getBoardWorkflow: ReturnType<typeof vi.fn>;
}

function fakes(projects: board.BoardProject[], overrides: Partial<Fakes> = {}): Fakes {
  return {
    listBoardProjects: vi.fn(async () => create(board.BoardProjectsSchema, { projects })),
    getBoardProject: vi.fn(async (request: { projectId: string }) =>
      projects.find((item) => item.id === request.projectId),
    ),
    createBoardProject: vi.fn(),
    changeBoardProject: vi.fn(),
    getBoardWorkflow: vi.fn(async () => create(board.BoardWorkflowSchema, {})),
    ...overrides,
  };
}

async function renderScreen(client: Fakes) {
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const root = createRootRoute({
    component: () => (
      <QueryClientProvider client={queryClient}>
        <BoardClientProvider client={client as unknown as BoardClient}>
          <ProjectsScreen boardId="brd-1" />
        </BoardClientProvider>
      </QueryClientProvider>
    ),
  });
  const router = createRouter({ routeTree: root, history: createMemoryHistory({ initialEntries: ['/'] }) });
  render(<RouterProvider router={router as never} />);
  await screen.findByRole('heading', { name: 'Projects' });
}

const lastAction = (fake: ReturnType<typeof vi.fn>) => fake.mock.calls.at(-1)![0] as board.ChangeBoardProjectRequest;

describe('Projects', () => {
  it('creates the first project and omits dates that were left empty', async () => {
    const created = project({
      progress: { calculationScope: 'visible' },
      members: [],
      milestones: [],
      healthUpdates: [],
    });
    const client = fakes([], {
      createBoardProject: vi.fn(async () => created),
      getBoardProject: vi.fn(async () => created),
    });
    await renderScreen(client);
    await userEvent.type(await screen.findByLabelText('Project name'), 'Billing reliability');
    await userEvent.type(screen.getByLabelText('Lead ID'), 'owner');
    await userEvent.type(screen.getByLabelText('Outcome'), 'No missed invoices');
    await userEvent.type(screen.getByLabelText('Start'), '2026-01-01');
    await userEvent.click(screen.getByRole('button', { name: 'Create project' }));
    expect(await screen.findByText('No eligible issues')).toBeInTheDocument();
    const request = client.createBoardProject.mock.calls[0]![0] as board.CreateBoardProjectRequest;
    expect(request).toMatchObject({
      boardId: 'brd-1',
      name: 'Billing reliability',
      leadId: 'owner',
      outcome: 'No missed invoices',
      startDate: '2026-01-01',
    });
    expect(request.projectId).toMatch(/^bpr_[0-7][0-9a-hjkmnp-tv-z]{25}$/);
    expect(request.targetDate).toBeUndefined();
  });

  it('asks for the required project fields', async () => {
    const client = fakes([]);
    await renderScreen(client);
    await userEvent.click(await screen.findByRole('button', { name: 'Create project' }));
    expect(await screen.findByText('Project name is required')).toBeInTheDocument();
    expect(client.createBoardProject).not.toHaveBeenCalled();
  });

  it('shows the summary, progress, health, timeline and linked issues', async () => {
    await renderScreen(fakes([project()]));
    const summary = await screen.findByRole('region', { name: 'Project summary' });
    expect(within(summary).getByText('Visible issues only')).toBeInTheDocument();
    expect(within(summary).getByText('1 of 2 eligible issues complete (50%)')).toBeInTheDocument();
    expect(within(summary).getByRole('progressbar', { name: 'Visible issue progress' })).toHaveAttribute('value', '50');
    expect(within(summary).getByText('At risk · 2026-02-03 · owner · Review pending')).toBeInTheDocument();
    expect(within(summary).getByText('Active · Lead owner')).toBeInTheDocument();
    const timeline = within(screen.getByRole('region', { name: 'Timeline' })).getAllByRole('listitem');
    expect(timeline.map((item) => item.querySelector('span')?.textContent)).toEqual([
      '2026-01-01 · Start',
      '2026-02-15 · Review',
      '2026-03-01 · Target · Fix billing',
      '2026-04-01 · Target',
    ]);
    const issues = screen.getByRole('region', { name: 'Linked issues' });
    expect(within(issues).getAllByRole('link')).toHaveLength(2);
    expect(within(issues).getByRole('link', { name: '#1 Fix billing' })).toBeInTheDocument();
    expect(within(issues).getByText('Done')).toBeInTheDocument();
  });

  it('labels linked issues with workflow step names', async () => {
    const steps = [{ id: 'wfs-x', name: 'Investigating', baseStatus: board.IssueStatus.IN_PROGRESS }];
    const client = fakes([project({ members: [member(1n, 'Fix billing', { workflowStepId: 'wfs-x' })] })], {
      getBoardWorkflow: vi.fn(async () => create(board.BoardWorkflowSchema, { steps })),
    });
    await renderScreen(client);
    expect(await screen.findByText('Investigating')).toBeInTheDocument();
  });

  it('shows no eligible issues and the empty states', async () => {
    await renderScreen(
      fakes([
        project({
          members: [],
          milestones: [],
          healthUpdates: [],
          latestHealthUpdateId: undefined,
          startDate: undefined,
          targetDate: undefined,
          progress: { calculationScope: 'visible' },
        }),
      ]),
    );
    expect(await screen.findByText('No eligible issues')).toBeInTheDocument();
    expect(screen.getByText('No health update')).toBeInTheDocument();
    expect(screen.getByText('No dates planned')).toBeInTheDocument();
    expect(screen.getByText('No visible issues')).toBeInTheDocument();
    expect(screen.queryByText('Health history')).not.toBeInTheDocument();
  });

  it('lists the health history from newest to oldest', async () => {
    const older = {
      id: 'h0',
      author: 'owner',
      health: 'on_track',
      explanation: 'Kickoff',
      occurredOn: '2026-01-05',
      createdAtMs: 0n,
    };
    const client = fakes([project({ healthUpdates: [older, ...project().healthUpdates] })]);
    await renderScreen(client);
    const history = (await screen.findByText('Health history')).closest('details')!;
    const rows = within(history)
      .getAllByText(/ · /)
      .map((node) => node.textContent);
    expect(rows).toEqual(['At risk · 2026-02-03 · owner · Review pending', 'On track · 2026-01-05 · owner · Kickoff']);
  });

  it('hides every editing control from a reader', async () => {
    await renderScreen(fakes([project({ canEdit: false })]));
    await screen.findByText('Visible issues only');
    for (const text of ['Edit project', 'New health update', 'New milestone', 'Edit milestone', 'Unlink']) {
      expect(screen.queryByText(text)).not.toBeInTheDocument();
    }
    expect(screen.queryByRole('form', { name: 'Link issue' })).not.toBeInTheDocument();
  });

  it('links an issue with optional planned dates left out', async () => {
    const client = fakes([project()], { changeBoardProject: vi.fn(async () => project({ revision: 4n })) });
    await renderScreen(client);
    const form = await screen.findByRole('form', { name: 'Link issue' });
    expect(within(form).getByLabelText('Source board ID')).toHaveValue('brd-1');
    await userEvent.type(within(form).getByLabelText('Issue number or ID'), '7');
    await userEvent.type(within(form).getByLabelText('Planned target'), '2026-03-01');
    await userEvent.click(within(form).getByRole('button', { name: 'Link issue' }));
    await vi.waitFor(() => expect(client.changeBoardProject).toHaveBeenCalled());
    const request = lastAction(client.changeBoardProject);
    expect(request).toMatchObject({ boardId: 'brd-1', projectId: 'bpr-1', ifRevision: 3n });
    expect(request.action.case).toBe('link');
    const issue = (request.action.value as board.ProjectLinks).issues[0]!;
    expect(issue).toMatchObject({ boardId: 'brd-1', issueId: '7', plannedTargetDate: '2026-03-01' });
    expect(issue.plannedStartDate).toBeUndefined();
  });

  it('unlinks an issue', async () => {
    const client = fakes([project()], { changeBoardProject: vi.fn(async () => project({ revision: 4n })) });
    await renderScreen(client);
    await userEvent.click((await screen.findAllByRole('button', { name: 'Unlink' }))[0]!);
    const request = lastAction(client.changeBoardProject);
    expect(request.action).toMatchObject({ case: 'unlink', value: { boardId: 'brd-1', issueId: 'iss-1' } });
  });

  it('adds, edits and removes a milestone', async () => {
    const client = fakes([project()], { changeBoardProject: vi.fn(async () => project({ revision: 4n })) });
    await renderScreen(client);
    const add = await screen.findByRole('form', { name: 'Add milestone' });
    await userEvent.type(within(add).getByLabelText('Milestone name'), 'Launch');
    await userEvent.type(within(add).getByLabelText('Milestone date'), '2026-03-20');
    await userEvent.click(within(add).getByRole('button', { name: 'Add milestone' }));
    await vi.waitFor(() => expect(client.changeBoardProject).toHaveBeenCalledTimes(1));
    expect(lastAction(client.changeBoardProject).action).toMatchObject({
      case: 'saveMilestone',
      value: { name: 'Launch', date: '2026-03-20', position: 1 },
    });

    const edit = await screen.findByRole('form', { name: 'Save milestone' });
    const date = within(edit).getByLabelText('Milestone date');
    await userEvent.clear(date);
    await userEvent.type(date, '2026-02-20');
    await userEvent.click(within(edit).getByRole('button', { name: 'Save milestone' }));
    await vi.waitFor(() => expect(client.changeBoardProject).toHaveBeenCalledTimes(2));
    expect(lastAction(client.changeBoardProject).action).toMatchObject({
      case: 'saveMilestone',
      value: { id: 'm1', name: 'Review', date: '2026-02-20', position: 0 },
    });

    await userEvent.click(screen.getByRole('button', { name: 'Remove milestone' }));
    await vi.waitFor(() => expect(client.changeBoardProject).toHaveBeenCalledTimes(3));
    expect(lastAction(client.changeBoardProject).action).toEqual({ case: 'removeMilestone', value: 'm1' });
  });

  it('edits the plan and clears a date with an empty string', async () => {
    const client = fakes([project()], { changeBoardProject: vi.fn(async () => project({ revision: 4n })) });
    await renderScreen(client);
    const form = await screen.findByRole('form', { name: 'Save plan' });
    await userEvent.clear(within(form).getByLabelText('Target'));
    await userEvent.clear(within(form).getByLabelText('Project name'));
    await userEvent.type(within(form).getByLabelText('Project name'), 'Billing');
    await userEvent.click(within(form).getByRole('button', { name: 'Save plan' }));
    await vi.waitFor(() => expect(client.changeBoardProject).toHaveBeenCalled());
    expect(lastAction(client.changeBoardProject).action).toMatchObject({
      case: 'details',
      value: {
        name: 'Billing',
        leadId: 'owner',
        outcome: 'No missed invoices',
        startDate: '2026-01-01',
        targetDate: '',
      },
    });
  });

  it('changes the lifecycle', async () => {
    const client = fakes([project()], { changeBoardProject: vi.fn(async () => project({ revision: 4n })) });
    await renderScreen(client);
    const form = await screen.findByRole('form', { name: 'Change lifecycle' });
    await userEvent.selectOptions(within(form).getByLabelText('Lifecycle'), 'archived');
    await userEvent.click(within(form).getByRole('button', { name: 'Change lifecycle' }));
    await vi.waitFor(() => expect(client.changeBoardProject).toHaveBeenCalled());
    expect(lastAction(client.changeBoardProject).action).toEqual({ case: 'lifecycle', value: 'archived' });
  });

  it('keeps the health update id across a failed post and then shows the update', async () => {
    const posted = project({
      revision: 4n,
      healthUpdates: [
        {
          id: 'h2',
          author: 'owner',
          health: 'off_track',
          explanation: 'Slipping',
          occurredOn: '2026-02-10',
          createdAtMs: 2n,
        },
      ],
      latestHealthUpdateId: 'h2',
    });
    const change = vi
      .fn()
      .mockRejectedValueOnce(new ConnectError('network down', Code.Unavailable))
      .mockResolvedValueOnce(posted);
    await renderScreen(fakes([project()], { changeBoardProject: change }));
    const form = await screen.findByRole('form', { name: 'Post update' });
    await userEvent.selectOptions(within(form).getByLabelText('Health'), 'off_track');
    await userEvent.clear(within(form).getByLabelText('Update date'));
    await userEvent.type(within(form).getByLabelText('Update date'), '2026-02-10');
    await userEvent.type(within(form).getByLabelText('Explanation'), 'Slipping');
    await userEvent.click(within(form).getByRole('button', { name: 'Post update' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('network down');
    await userEvent.click(
      within(screen.getByRole('form', { name: 'Post update' })).getByRole('button', { name: 'Post update' }),
    );
    expect(
      await within(screen.getByRole('region', { name: 'Project summary' })).findByText(/Slipping/),
    ).toBeInTheDocument();
    const [first, second] = change.mock.calls.map((call) => call[0] as board.ChangeBoardProjectRequest);
    expect((first!.action.value as board.PostProjectHealth).id).toBe(
      (second!.action.value as board.PostProjectHealth).id,
    );
    expect(second!.action.value).toMatchObject({
      health: 'off_track',
      occurredOn: '2026-02-10',
      explanation: 'Slipping',
    });
  });

  it('keeps the health update id when another saved change remounts the form, and renews it after a post', async () => {
    const change = vi
      .fn()
      .mockRejectedValueOnce(new ConnectError('network down', Code.Unavailable))
      .mockResolvedValueOnce(project({ revision: 4n }))
      .mockResolvedValueOnce(project({ revision: 5n }))
      .mockResolvedValueOnce(project({ revision: 6n }));
    await renderScreen(fakes([project()], { changeBoardProject: change }));
    const post = async () => {
      const form = await screen.findByRole('form', { name: 'Post update' });
      await userEvent.clear(within(form).getByLabelText('Explanation'));
      await userEvent.type(within(form).getByLabelText('Explanation'), 'Slipping');
      await userEvent.click(within(form).getByRole('button', { name: 'Post update' }));
    };
    await post();
    expect(await screen.findByRole('alert')).toHaveTextContent('network down');
    await userEvent.click(screen.getAllByRole('button', { name: 'Unlink' })[0]!);
    await vi.waitFor(() => expect(change).toHaveBeenCalledTimes(2));
    await post();
    await vi.waitFor(() => expect(change).toHaveBeenCalledTimes(3));
    await post();
    await vi.waitFor(() => expect(change).toHaveBeenCalledTimes(4));
    const ids = change.mock.calls
      .map((call) => (call[0] as board.ChangeBoardProjectRequest).action)
      .filter((action) => action.case === 'healthUpdate')
      .map((action) => (action.value as board.PostProjectHealth).id);
    expect(ids).toHaveLength(3);
    expect(ids[1]).toBe(ids[0]);
    expect(ids[2]).not.toBe(ids[1]);
  });

  it('keeps a draft in one section when another section saves', async () => {
    const client = fakes([project()], { changeBoardProject: vi.fn(async () => project({ revision: 4n })) });
    await renderScreen(client);
    const plan = await screen.findByRole('form', { name: 'Save plan' });
    await userEvent.clear(within(plan).getByLabelText('Project name'));
    await userEvent.type(within(plan).getByLabelText('Project name'), 'Billing draft');
    const health = screen.getByRole('form', { name: 'Post update' });
    await userEvent.type(within(health).getByLabelText('Explanation'), 'Half written');
    await userEvent.click(screen.getAllByRole('button', { name: 'Unlink' })[0]!);
    await vi.waitFor(() => expect(client.changeBoardProject).toHaveBeenCalledTimes(1));
    await screen.findAllByRole('button', { name: 'Unlink' });
    expect(within(screen.getByRole('form', { name: 'Save plan' })).getByLabelText('Project name')).toHaveValue(
      'Billing draft',
    );
    expect(within(screen.getByRole('form', { name: 'Post update' })).getByLabelText('Explanation')).toHaveValue(
      'Half written',
    );
  });

  it('resets a saved form to the saved project', async () => {
    const client = fakes([project()], {
      changeBoardProject: vi.fn(async () => project({ revision: 4n, name: 'Billing' })),
    });
    await renderScreen(client);
    const form = await screen.findByRole('form', { name: 'Save plan' });
    await userEvent.clear(within(form).getByLabelText('Project name'));
    await userEvent.type(within(form).getByLabelText('Project name'), 'Billing');
    await userEvent.click(within(form).getByRole('button', { name: 'Save plan' }));
    expect(await screen.findByText('Billing', { selector: 'h2' })).toBeInTheDocument();
    expect(within(screen.getByRole('form', { name: 'Save plan' })).getByLabelText('Project name')).toHaveValue(
      'Billing',
    );
  });

  it('gives each new milestone its own id', async () => {
    const client = fakes([project()], {
      changeBoardProject: vi
        .fn()
        .mockResolvedValueOnce(project({ revision: 4n }))
        .mockResolvedValueOnce(project({ revision: 5n })),
    });
    await renderScreen(client);
    const add = async (name: string, date: string) => {
      const form = await screen.findByRole('form', { name: 'Add milestone' });
      await userEvent.type(within(form).getByLabelText('Milestone name'), name);
      await userEvent.type(within(form).getByLabelText('Milestone date'), date);
      await userEvent.click(within(form).getByRole('button', { name: 'Add milestone' }));
    };
    await add('Launch', '2026-03-20');
    await vi.waitFor(() => expect(client.changeBoardProject).toHaveBeenCalledTimes(1));
    await vi.waitFor(() =>
      expect(within(screen.getByRole('form', { name: 'Add milestone' })).getByLabelText('Milestone name')).toHaveValue(
        '',
      ),
    );
    await add('Beta', '2026-03-10');
    await vi.waitFor(() => expect(client.changeBoardProject).toHaveBeenCalledTimes(2));
    const [first, second] = client.changeBoardProject.mock.calls.map(
      (call) => ((call[0] as board.ChangeBoardProjectRequest).action.value as board.ProjectMilestone).id,
    );
    expect(second).not.toBe(first);
  });

  it('keeps the entered issue when a link is refused', async () => {
    const change = vi.fn().mockRejectedValue(new ConnectError('issue not found', Code.NotFound));
    await renderScreen(fakes([project()], { changeBoardProject: change }));
    const form = await screen.findByRole('form', { name: 'Link issue' });
    await userEvent.type(within(form).getByLabelText('Issue number or ID'), '7');
    await userEvent.click(within(form).getByRole('button', { name: 'Link issue' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('issue not found');
    expect(within(screen.getByRole('form', { name: 'Link issue' })).getByLabelText('Issue number or ID')).toHaveValue(
      '7',
    );
  });

  it('posts a new health update with a new id once Board shows the earlier one was recorded', async () => {
    let recorded: board.ProjectHealthUpdate | undefined;
    const change = vi.fn(async (request: board.ChangeBoardProjectRequest) => {
      if (!recorded) {
        const value = request.action.value as board.PostProjectHealth;
        const { id, health, explanation, occurredOn } = value;
        recorded = create(board.ProjectHealthUpdateSchema, {
          id,
          health,
          explanation,
          occurredOn,
          author: 'owner',
          createdAtMs: 2n,
        });
        throw new ConnectError('network down', Code.Unavailable);
      }
      return project({ revision: 5n });
    });
    const current = () =>
      recorded ? project({ revision: 4n, healthUpdates: [recorded], latestHealthUpdateId: recorded.id }) : project();
    const client = fakes([project()], {
      changeBoardProject: change,
      listBoardProjects: vi.fn(async () => create(board.BoardProjectsSchema, { projects: [current()] })),
      getBoardProject: vi.fn(async () => current()),
    });
    await renderScreen(client);
    const post = async (explanation: string) => {
      const form = await screen.findByRole('form', { name: 'Post update' });
      await userEvent.clear(within(form).getByLabelText('Explanation'));
      await userEvent.type(within(form).getByLabelText('Explanation'), explanation);
      await userEvent.click(within(form).getByRole('button', { name: 'Post update' }));
    };
    await post('Slipping');
    expect(await screen.findByRole('alert')).toHaveTextContent('network down');
    await userEvent.click(screen.getByRole('button', { name: 'Refresh' }));
    expect(await within(screen.getByRole('region', { name: 'Project summary' })).findByText(/Slipping/)).toBeTruthy();
    await post('Recovered');
    await vi.waitFor(() => expect(change).toHaveBeenCalledTimes(2));
    const [first, second] = change.mock.calls.map(
      (call) => ((call[0] as board.ChangeBoardProjectRequest).action.value as board.PostProjectHealth).id,
    );
    expect(second).not.toBe(first);
  });

  it('keeps a saved project when an older refetch finishes after the save', async () => {
    let release: () => void = () => undefined;
    let calls = 0;
    const get = vi.fn(async () => {
      calls += 1;
      if (calls > 1) await new Promise<void>((resolve) => (release = resolve));
      return project();
    });
    const client = fakes([project()], {
      getBoardProject: get,
      changeBoardProject: vi.fn(async () => project({ revision: 4n, name: 'Billing' })),
    });
    await renderScreen(client);
    await screen.findByText('Billing reliability', { selector: 'h2' });
    await userEvent.click(screen.getByRole('button', { name: 'Refresh' }));
    await vi.waitFor(() => expect(get).toHaveBeenCalledTimes(2));
    await userEvent.click(screen.getAllByRole('button', { name: 'Unlink' })[0]!);
    expect(await screen.findByText('Billing', { selector: 'h2' })).toBeInTheDocument();
    release();
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(screen.getByText('Billing', { selector: 'h2' })).toBeInTheDocument();
  });

  it('links each issue to its page and names steps only for issues of this board', async () => {
    const steps = [{ id: 'wfs_x', name: 'Investigating', baseStatus: board.IssueStatus.IN_PROGRESS }];
    const members = [
      member(1n, 'Fix billing', { issueId: 'iss_1', workflowStepId: 'wfs_x' }),
      member(2n, 'Elsewhere', { boardId: 'brd-2', issueId: 'iss_2', workflowStepId: 'wfs_x' }),
    ];
    const client = fakes([project({ members })], {
      getBoardWorkflow: vi.fn(async () => create(board.BoardWorkflowSchema, { steps })),
    });
    await renderScreen(client);
    const issues = await screen.findByRole('region', { name: 'Linked issues' });
    expect(await within(issues).findByText('Investigating')).toBeInTheDocument();
    expect(within(issues).getByRole('link', { name: '#1 Fix billing' })).toHaveAttribute(
      'href',
      '/boards/brd-1/issues/iss_1',
    );
    const other = within(issues).getByRole('link', { name: '#2 Elsewhere' });
    expect(other).toHaveAttribute('href', '/boards/brd-2/issues/iss_2');
    expect(within(other.closest('li')!).getByText('Todo')).toBeInTheDocument();
  });

  it('tells the operator to refresh when the project changed underneath them', async () => {
    const change = vi.fn().mockRejectedValue(new ConnectError('revision', Code.Aborted));
    await renderScreen(fakes([project()], { changeBoardProject: change }));
    await userEvent.click((await screen.findAllByRole('button', { name: 'Unlink' }))[0]!);
    expect(await screen.findByRole('alert')).toHaveTextContent('This project changed. Refresh and try again.');
  });

  it('empties the page when a refresh is refused', async () => {
    const list = vi
      .fn()
      .mockResolvedValueOnce(create(board.BoardProjectsSchema, { projects: [project()] }))
      .mockRejectedValue(new ConnectError('Access revoked', Code.PermissionDenied));
    await renderScreen(fakes([project()], { listBoardProjects: list }));
    await screen.findByText('Visible issues only');
    await userEvent.click(screen.getByRole('button', { name: 'Refresh' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('Access revoked');
    expect(screen.queryByLabelText('Project')).not.toBeInTheDocument();
    expect(screen.queryByRole('region', { name: 'Project summary' })).not.toBeInTheDocument();
  });

  it('switches between projects and starts a new one from the picker', async () => {
    const other = project({
      id: 'bpr-2',
      name: 'Onboarding',
      outcome: 'Faster setup',
      progress: { calculationScope: 'visible' },
      members: [],
    });
    const client = fakes([project(), other]);
    await renderScreen(client);
    await screen.findByText('Billing reliability', { selector: 'h2' });
    await userEvent.selectOptions(screen.getByLabelText('Project'), 'bpr-2');
    expect(await screen.findByText('Onboarding', { selector: 'h2' })).toBeInTheDocument();
    expect(client.getBoardProject).toHaveBeenCalledWith({ boardId: 'brd-1', projectId: 'bpr-2' }, expect.anything());
    await userEvent.click(screen.getByRole('button', { name: 'New project' }));
    expect(await screen.findByRole('form', { name: 'Create project' })).toBeInTheDocument();
  });
});

it('links to the member board and uses the reader’s visible progress', async () => {
  await renderScreen(
    fakes([
      project({
        canEdit: false,
        members: [member(3n, 'Shared task', { boardId: 'remote', status: board.IssueStatus.DONE })],
        progress: {
          calculationScope: 'visible',
          visibleMembers: 1,
          eligibleMembers: 1,
          completedMembers: 1,
          percentCompleted: 100,
        },
      }),
    ]),
  );
  expect(await screen.findByText('1 of 1 eligible issues complete (100%)')).toBeVisible();
  expect(screen.getByRole('link', { name: '#3 Shared task' })).toHaveAttribute('href', '/boards/remote/issues/iss-3');
});
