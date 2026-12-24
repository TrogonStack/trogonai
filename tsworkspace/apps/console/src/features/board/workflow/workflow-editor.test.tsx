import { create, type MessageInitShape } from '@bufbuild/protobuf';
import { Code, ConnectError } from '@connectrpc/connect';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { render, screen, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { board } from '@trogonai/proto';
import { describe, expect, it, vi } from 'vitest';

import type { BoardClient } from '../client';
import { BoardClientProvider } from '../context';
import { WorkflowEditor } from './workflow-editor';

const step = (
  id: string,
  name: string,
  baseStatus: board.IssueStatus,
  position: number,
  extra: Omit<
    MessageInitShape<typeof board.BoardWorkflowStepSchema>,
    '$typeName' | 'id' | 'name' | 'baseStatus' | 'position'
  > = {},
) => create(board.BoardWorkflowStepSchema, { id, name, baseStatus, position, ...extra });

function workflow(
  steps: board.BoardWorkflowStep[],
  init: Omit<MessageInitShape<typeof board.BoardWorkflowSchema>, '$typeName' | 'steps'> = {},
) {
  return create(board.BoardWorkflowSchema, { revision: 5n, canEdit: true, steps, ...init });
}

const base = () => [
  step('wfs-backlog', 'Backlog', board.IssueStatus.BACKLOG, 0, { defaultForBase: true }),
  step('wfs-in-progress', 'In progress', board.IssueStatus.IN_PROGRESS, 1, {
    defaultForBase: true,
    issueCount: 3n,
    ruleCount: 1n,
  }),
  step('wfs-impl', 'Implementing', board.IssueStatus.IN_PROGRESS, 2),
];

type Fake = ReturnType<typeof vi.fn>;

function renderEditor(client: Record<string, Fake>) {
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  render(
    <QueryClientProvider client={queryClient}>
      <BoardClientProvider client={client as unknown as BoardClient}>
        <WorkflowEditor boardId="brd-1" />
      </BoardClientProvider>
    </QueryClientProvider>,
  );
}

const rowOf = (name: string) => screen.getByLabelText(`Name for ${name}`).closest('li')!;
const request = (fake: Fake, index = 0) => fake.mock.calls[index]![0];

describe('Workflow editor', () => {
  it('lists the steps in order with their counts and the revision', async () => {
    renderEditor({ getBoardWorkflow: vi.fn(async () => workflow(base())) });
    expect(await screen.findByText('Revision 5')).toBeInTheDocument();
    const rows = within(screen.getByRole('list', { name: 'Workflow steps' })).getAllByRole('listitem');
    expect(rows).toHaveLength(3);
    expect(within(rowOf('In progress')).getByText('3 issues, 1 rules')).toBeInTheDocument();
    expect(within(rowOf('In progress')).getByText('In progress', { selector: 'span' })).toBeInTheDocument();
    expect(within(rowOf('In progress')).getByRole('button', { name: 'Default' })).toBeDisabled();
    expect(within(rowOf('Implementing')).getByRole('button', { name: 'Make default' })).toBeEnabled();
    expect(within(rowOf('Backlog')).getByRole('button', { name: 'Move Backlog up' })).toBeDisabled();
    expect(within(rowOf('Implementing')).getByRole('button', { name: 'Move Implementing down' })).toBeDisabled();
  });

  it('adds a step against the current revision', async () => {
    const after = workflow([...base(), step('wfs-new', 'Investigating', board.IssueStatus.IN_PROGRESS, 3)], {
      revision: 6n,
    });
    const createStep = vi.fn(async () => after);
    renderEditor({ getBoardWorkflow: vi.fn(async () => workflow(base())), createBoardWorkflowStep: createStep });
    const form = await screen.findByRole('form', { name: 'Add a step' });
    await userEvent.type(within(form).getByLabelText('Step name'), 'Investigating');
    await userEvent.selectOptions(within(form).getByLabelText('Base status'), 'In progress');
    await userEvent.clear(within(form).getByLabelText('Position'));
    await userEvent.type(within(form).getByLabelText('Position'), '3');
    await userEvent.click(within(form).getByLabelText('Default for this base status'));
    await userEvent.click(within(form).getByRole('button', { name: 'Add step' }));
    expect(await screen.findByLabelText('Name for Investigating')).toBeInTheDocument();
    expect(screen.getByText('Revision 6')).toBeInTheDocument();
    expect(request(createStep)).toMatchObject({
      boardId: 'brd-1',
      ifRevision: 5n,
      name: 'Investigating',
      baseStatus: board.IssueStatus.IN_PROGRESS,
      position: 3,
      makeDefault: true,
    });
    expect(request(createStep).stepId).toMatch(/^wfs_[0-7][0-9a-hjkmnp-tv-z]{25}$/);
    expect(within(form).getByLabelText('Step name')).toHaveValue('');
  });

  it('requires a step name', async () => {
    const createStep = vi.fn();
    renderEditor({ getBoardWorkflow: vi.fn(async () => workflow(base())), createBoardWorkflowStep: createStep });
    await userEvent.click(await screen.findByRole('button', { name: 'Add step' }));
    expect(await screen.findByText('Step name is required')).toBeInTheDocument();
    expect(createStep).not.toHaveBeenCalled();
  });

  it('renames a step', async () => {
    const renamed = workflow(
      [base()[0]!, step('wfs-in-progress', 'Research', board.IssueStatus.IN_PROGRESS, 1), base()[2]!],
      { revision: 6n },
    );
    const update = vi.fn(async () => renamed);
    renderEditor({ getBoardWorkflow: vi.fn(async () => workflow(base())), updateBoardWorkflowStep: update });
    const name = await screen.findByLabelText('Name for In progress');
    await userEvent.clear(name);
    await userEvent.type(name, 'Research');
    await userEvent.click(within(rowOf('In progress')).getByRole('button', { name: 'Rename' }));
    expect(await screen.findByLabelText('Name for Research')).toBeInTheDocument();
    expect(request(update)).toMatchObject({
      boardId: 'brd-1',
      stepId: 'wfs-in-progress',
      ifRevision: 5n,
      name: 'Research',
    });
    expect(request(update).position).toBeUndefined();
  });

  it('moves a step and makes a step the default', async () => {
    const update = vi.fn(async () => workflow(base(), { revision: 6n }));
    renderEditor({ getBoardWorkflow: vi.fn(async () => workflow(base())), updateBoardWorkflowStep: update });
    await screen.findByText('Revision 5');
    await userEvent.click(within(rowOf('In progress')).getByRole('button', { name: 'Move In progress up' }));
    await screen.findByText('Revision 6');
    expect(request(update, 0)).toMatchObject({ stepId: 'wfs-in-progress', position: 0, ifRevision: 5n });
    await userEvent.click(within(rowOf('Backlog')).getByRole('button', { name: 'Move Backlog down' }));
    await vi.waitFor(() => expect(update).toHaveBeenCalledTimes(2));
    expect(request(update, 1)).toMatchObject({ stepId: 'wfs-backlog', position: 1, ifRevision: 6n });
    await userEvent.click(within(rowOf('Implementing')).getByRole('button', { name: 'Make default' }));
    await vi.waitFor(() => expect(update).toHaveBeenCalledTimes(3));
    expect(request(update, 2)).toMatchObject({ stepId: 'wfs-impl', makeDefault: true });
  });

  it('retires a step into a replacement of the same base status', async () => {
    const after = workflow(
      [
        base()[0]!,
        step('wfs-in-progress', 'In progress', board.IssueStatus.IN_PROGRESS, 1, {
          retired: true,
          replacementStepId: 'wfs-impl',
        }),
        base()[2]!,
      ],
      { revision: 6n },
    );
    const retire = vi.fn(async () => after);
    renderEditor({ getBoardWorkflow: vi.fn(async () => workflow(base())), retireBoardWorkflowStep: retire });
    await userEvent.click(
      await within(await screen.findByLabelText('Name for In progress').then((node) => node.closest('li')!)).findByRole(
        'button',
        { name: 'Retire' },
      ),
    );
    const dialog = await screen.findByRole('dialog');
    expect(within(dialog).getByText('In progress has 3 issues and 1 rule references.')).toBeInTheDocument();
    const options = within(within(dialog).getByLabelText('Replacement'))
      .getAllByRole('option')
      .map((option) => option.textContent);
    expect(options).toEqual(['Choose a replacement', 'Implementing']);
    expect(within(dialog).getByRole('button', { name: 'Retire step' })).toBeDisabled();
    await userEvent.selectOptions(within(dialog).getByLabelText('Replacement'), 'Implementing');
    await userEvent.click(within(dialog).getByRole('button', { name: 'Retire step' }));
    await vi.waitFor(() => expect(screen.queryByRole('dialog')).not.toBeInTheDocument());
    expect(request(retire)).toMatchObject({
      stepId: 'wfs-in-progress',
      ifRevision: 5n,
      replacementStepId: 'wfs-impl',
      confirmedIssueCount: 3n,
      confirmedRuleCount: 1n,
    });
    expect(screen.queryByLabelText('Name for In progress')).not.toBeInTheDocument();
    await userEvent.click(screen.getByText('Retired steps'));
    expect(screen.getByText('In progress (In progress) → Implementing')).toBeInTheDocument();
  });

  it('retires an unused, non-default step without a replacement when none is chosen', async () => {
    const retire = vi.fn(async () => workflow(base(), { revision: 6n }));
    renderEditor({ getBoardWorkflow: vi.fn(async () => workflow(base())), retireBoardWorkflowStep: retire });
    await screen.findByText('Revision 5');
    await userEvent.click(within(rowOf('Implementing')).getByRole('button', { name: 'Retire' }));
    const dialog = await screen.findByRole('dialog');
    const options = within(within(dialog).getByLabelText('Replacement'))
      .getAllByRole('option')
      .map((option) => option.textContent);
    expect(options).toEqual(['No replacement', 'In progress']);
    await userEvent.click(within(dialog).getByRole('button', { name: 'Retire step' }));
    await vi.waitFor(() => expect(retire).toHaveBeenCalled());
    expect(request(retire).replacementStepId).toBeUndefined();
  });

  it('cannot retire the last active step of a base status', async () => {
    const retire = vi.fn();
    renderEditor({ getBoardWorkflow: vi.fn(async () => workflow(base())), retireBoardWorkflowStep: retire });
    await screen.findByText('Revision 5');
    await userEvent.click(within(rowOf('Backlog')).getByRole('button', { name: 'Retire' }));
    const dialog = await screen.findByRole('dialog');
    expect(within(dialog).getByText('Add another Backlog step before retiring this one.')).toBeInTheDocument();
    expect(within(dialog).queryByLabelText('Replacement')).not.toBeInTheDocument();
    expect(within(dialog).getByRole('button', { name: 'Retire step' })).toBeDisabled();
  });

  it('keeps the retire dialog open with the refusal so a replacement can be chosen', async () => {
    const retire = vi
      .fn()
      .mockRejectedValueOnce(new ConnectError('select a replacement', Code.InvalidArgument))
      .mockResolvedValue(workflow(base(), { revision: 6n }));
    renderEditor({ getBoardWorkflow: vi.fn(async () => workflow(base())), retireBoardWorkflowStep: retire });
    await screen.findByText('Revision 5');
    await userEvent.click(within(rowOf('Implementing')).getByRole('button', { name: 'Retire' }));
    const dialog = await screen.findByRole('dialog');
    await userEvent.click(within(dialog).getByRole('button', { name: 'Retire step' }));
    expect(await within(dialog).findByRole('alert')).toHaveTextContent('select a replacement');
    await userEvent.selectOptions(within(dialog).getByLabelText('Replacement'), 'In progress');
    await userEvent.click(within(dialog).getByRole('button', { name: 'Retire step' }));
    await vi.waitFor(() => expect(screen.queryByRole('dialog')).not.toBeInTheDocument());
    expect(request(retire, 1).replacementStepId).toBe('wfs-in-progress');
  });

  it('keeps the retire dialog open and confirms the reloaded counts after the references changed', async () => {
    const changed = [
      base()[0]!,
      base()[1]!,
      step('wfs-impl', 'Implementing', board.IssueStatus.IN_PROGRESS, 2, { issueCount: 2n }),
    ];
    const get = vi
      .fn()
      .mockResolvedValueOnce(workflow(base()))
      .mockResolvedValue(workflow(changed, { revision: 9n }));
    const retire = vi
      .fn()
      .mockRejectedValueOnce(new ConnectError('workflow references changed', Code.Aborted))
      .mockResolvedValue(workflow(changed, { revision: 10n }));
    renderEditor({ getBoardWorkflow: get, retireBoardWorkflowStep: retire });
    await screen.findByText('Revision 5');
    await userEvent.click(within(rowOf('Implementing')).getByRole('button', { name: 'Retire' }));
    const dialog = await screen.findByRole('dialog');
    await userEvent.click(within(dialog).getByRole('button', { name: 'Retire step' }));
    expect(await screen.findByText('Revision 9')).toBeInTheDocument();
    expect(screen.getByRole('dialog')).toBe(dialog);
    expect(within(dialog).getByRole('alert')).toHaveTextContent('The workflow changed');
    expect(within(dialog).getByText('Implementing has 2 issues and 0 rule references.')).toBeInTheDocument();
    await userEvent.selectOptions(within(dialog).getByLabelText('Replacement'), 'In progress');
    await userEvent.click(within(dialog).getByRole('button', { name: 'Retire step' }));
    await vi.waitFor(() => expect(screen.queryByRole('dialog')).not.toBeInTheDocument());
    expect(request(retire, 1)).toMatchObject({
      ifRevision: 9n,
      confirmedIssueCount: 2n,
      replacementStepId: 'wfs-in-progress',
    });
  });

  it('keeps the retire dialog open while the retirement is pending', async () => {
    let finish: (value: board.BoardWorkflow) => void = () => undefined;
    const retire = vi.fn(() => new Promise<board.BoardWorkflow>((resolve) => (finish = resolve)));
    renderEditor({ getBoardWorkflow: vi.fn(async () => workflow(base())), retireBoardWorkflowStep: retire });
    await screen.findByText('Revision 5');
    await userEvent.click(within(rowOf('Implementing')).getByRole('button', { name: 'Retire' }));
    const dialog = await screen.findByRole('dialog');
    await userEvent.click(within(dialog).getByRole('button', { name: 'Retire step' }));
    await vi.waitFor(() => expect(retire).toHaveBeenCalled());
    expect(within(dialog).getByRole('button', { name: 'Cancel' })).toBeDisabled();
    await userEvent.keyboard('{Escape}');
    expect(screen.getByRole('dialog')).toBe(dialog);
    finish(workflow(base(), { revision: 6n }));
    await vi.waitFor(() => expect(screen.queryByRole('dialog')).not.toBeInTheDocument());
  });

  it('shows a rejected change and keeps the dialog flow usable', async () => {
    const update = vi.fn().mockRejectedValue(new ConnectError('Name is already used', Code.InvalidArgument));
    renderEditor({ getBoardWorkflow: vi.fn(async () => workflow(base())), updateBoardWorkflowStep: update });
    await userEvent.click(
      within((await screen.findByLabelText('Name for Backlog')).closest('li')!).getByRole('button', { name: 'Rename' }),
    );
    expect(await screen.findByRole('alert')).toHaveTextContent('Name is already used');
  });

  it('is read-only without edit rights', async () => {
    renderEditor({ getBoardWorkflow: vi.fn(async () => workflow(base(), { canEdit: false })) });
    expect(await screen.findByText('Implementing')).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Retire' })).not.toBeInTheDocument();
    expect(screen.queryByRole('form', { name: 'Add a step' })).not.toBeInTheDocument();
    expect(screen.getByText('You can view this workflow but not change it.')).toBeInTheDocument();
  });

  it('shows a load failure', async () => {
    renderEditor({ getBoardWorkflow: vi.fn().mockRejectedValue(new ConnectError('No access', Code.PermissionDenied)) });
    expect(await screen.findByRole('alert')).toHaveTextContent('No access');
  });
});
