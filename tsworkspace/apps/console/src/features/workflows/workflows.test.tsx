import { create } from '@bufbuild/protobuf';
import { Code, ConnectError, createClient, createRouterTransport, type ServiceImpl } from '@connectrpc/connect';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { workflowManagement as api } from '@trogonai/proto';
import { expect, it, vi } from 'vitest';
import { parse } from 'yaml';

import { starter } from './recipes';
import { Workflows } from './workflows';

const service = api.WorkflowManagementService;
const workflow = create(api.WorkflowSchema, {
  name: 'summarize',
  recipe: starter('issue'),
  revision: 'v1',
  enabled: true,
});
const run = create(api.RunSchema, {
  id: 'run-1',
  workflow: workflow.name,
  revision: 'v1',
  decisionRevision: 'decision-1',
  createdAt: '2026-01-02T15:20:00Z',
  status: 'publication',
  subject: 'owner/repository · change 10',
  output: 'Private draft',
  steps: [{ key: 'analyze', status: 'completed', output: 'Step output', sessionId: 'session-1' }],
});

function open(methods: Partial<ServiceImpl<typeof service>> = {}) {
  const client = createClient(
    service,
    createRouterTransport((router) =>
      router.service(service, {
        listWorkflows: () => ({ workflows: [workflow] }),
        listRuns: () => ({ runs: [] }),
        ...methods,
      }),
    ),
  );
  const queries = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  render(
    <QueryClientProvider client={queries}>
      <Workflows client={client} />
    </QueryClientProvider>,
  );
  return queries;
}
const click = async (name: string) => fireEvent.click(await screen.findByRole('button', { name }));
const dialogButton = async (name: string) =>
  fireEvent.click(within(await screen.findByRole('dialog')).getByRole('button', { name }));

it('explains schedule binding and saves the scheduled starter with automatic runs off', async () => {
  const save = vi.fn((_req: api.SaveWorkflowRequest) => ({ workflow }));
  open({ saveWorkflow: save });
  await click('New workflow');
  fireEvent.click(await screen.findByText('Scheduled'));
  expect(await screen.findByText(/link the schedule ID/)).toBeInTheDocument();
  expect(screen.getByRole('checkbox', { name: 'Enable automatic event starts' })).not.toBeChecked();
  await dialogButton('Save workflow');
  await waitFor(() => expect(save).toHaveBeenCalledOnce());
  const [request] = save.mock.calls[0];
  expect(request).toMatchObject({ name: 'daily-report', enabled: false });
  expect(parse(request.recipe)).toMatchObject({
    on: { source: 'scheduler.occurrence', inputs: { title: 'data.title', at: 'occurrence_at' } },
    inputs: { title: 'prompt', at: 'prompt' },
  });
});

it('creates a disabled GitHub recipe and keeps the draft on conflict', async () => {
  const save = vi.fn((_req: api.SaveWorkflowRequest) => {
    throw new ConnectError('already exists', Code.AlreadyExists);
  });
  open({ saveWorkflow: save });
  await click('New workflow');
  fireEvent.click(await screen.findByText('GitHub review'));
  const recipe = await screen.findByLabelText('Recipe');
  expect(recipe).toHaveValue(starter('review'));
  await dialogButton('Save workflow');
  expect(await screen.findByRole('alert')).toHaveTextContent(/name is taken/);
  expect(save.mock.calls[0][0]).toMatchObject({
    name: 'private-review',
    expectedRevision: '',
    enabled: false,
    recipe: starter('review'),
  });
  expect(recipe).toHaveValue(starter('review'));
});

it('checks the saved name and sends the JSON edit, enablement and deletion against the displayed revision', async () => {
  const save = vi.fn((_req: api.SaveWorkflowRequest) => ({ workflow }));
  const remove = vi.fn((_req: api.DeleteWorkflowRequest) => ({}));
  open({ saveWorkflow: save, deleteWorkflow: remove });
  await click('Edit summarize');
  const recipe = await screen.findByLabelText('Recipe');
  fireEvent.change(recipe, { target: { value: starter('review') } });
  await dialogButton('Save workflow');
  expect(await screen.findByRole('alert')).toHaveTextContent('Keep the saved name');
  expect(save).not.toHaveBeenCalled();
  const source = JSON.stringify({
    name: 'summarize',
    steps: [{ type: 'step', id: 'summary', agent: 'reviewer', prompt: 'Summarize.' }],
  });
  fireEvent.change(recipe, { target: { value: source } });
  await dialogButton('Save workflow');
  await waitFor(() => expect(save).toHaveBeenCalledOnce());
  expect(save.mock.calls[0][0]).toMatchObject({ recipe: source, name: 'summarize', expectedRevision: 'v1' });
  await click('Disable');
  await dialogButton('Disable trigger');
  await waitFor(() => expect(save).toHaveBeenCalledTimes(2));
  expect(save.mock.calls[1][0]).toMatchObject({ enabled: false, recipe: workflow.recipe, expectedRevision: 'v1' });
  await click('Delete summarize');
  expect(remove).not.toHaveBeenCalled();
  await dialogButton('Delete workflow');
  await waitFor(() => expect(remove).toHaveBeenCalledOnce());
  expect(remove.mock.calls[0][0]).toMatchObject({ name: 'summarize', expectedRevision: 'v1' });
});

const aliasedRecipe = `name: summarize
inputs: {title: &hint prompt, body: *hint}
steps: [{type: step, id: summary, agent: reviewer, prompt: "Summarize {{title}} and {{body}}."}]`;

it.each(['New workflow', 'Edit summarize'])('preserves YAML aliases when saving via %s', async (action) => {
  const save = vi.fn((_req: api.SaveWorkflowRequest) => ({ workflow }));
  open({ saveWorkflow: save });
  await click(action);
  fireEvent.change(await screen.findByLabelText('Recipe'), { target: { value: aliasedRecipe } });
  await dialogButton('Save workflow');
  await waitFor(() => expect(save).toHaveBeenCalledOnce());
  expect(save.mock.calls[0][0]).toMatchObject({ name: 'summarize', recipe: aliasedRecipe });
});

it('discovers manual inputs declared using YAML aliases', async () => {
  const start = vi.fn((_req: api.StartRunRequest) => ({ run }));
  open({
    listWorkflows: () => ({ workflows: [{ ...workflow, recipe: aliasedRecipe }] }),
    startRun: start,
    getRun: () => ({ run }),
  });
  await click('Run');
  const inputs = await screen.findByLabelText('Inputs (JSON)');
  expect(inputs).toHaveValue(JSON.stringify({ title: '', body: '' }, null, 2));
  const inputsJson = '{"title":"Topic","body":"Details"}';
  fireEvent.change(inputs, { target: { value: inputsJson } });
  await dialogButton('Start run');
  await waitFor(() => expect(start).toHaveBeenCalledOnce());
  expect(start.mock.calls[0][0]).toMatchObject({ inputsJson });
});

it.each([
  ['invalid syntax', 'name: summarize\nsteps: ['],
  ['recursive aliases', 'name: summarize\nsteps: &loop [{type: sequence, id: group, steps: *loop}]'],
  ['excessive aliases', `name: summarize\nsteps: [&step example, ${'*step, '.repeat(110)}]`],
])('offers a repair instead of starting with empty inputs for %s', async (_, recipe) => {
  const start = vi.fn(() => ({ run }));
  open({ listWorkflows: () => ({ workflows: [{ ...workflow, recipe }] }), startRun: start });
  expect(await screen.findByRole('button', { name: 'Run' })).toBeDisabled();
  expect(screen.getByRole('alert')).toHaveTextContent(/Edit the recipe/);
  await click('Edit summarize');
  expect(await screen.findByLabelText('Recipe')).toHaveValue(recipe);
  expect(start).not.toHaveBeenCalled();
});

it.each([
  {
    recipe: 'name: summarize\nsteps: [{type: include, id: child, path: summary.workflow.yaml}]',
    inputsJson: '{"title":"Test"}',
    invalid: '[]',
  },
  {
    recipe: `name: summarize
inputs: {title: prompt}
steps:
  - type: parallel
    id: group
    joinPolicy: all
    branches:
      - type: sequence
        id: sequence
        steps: [{type: include, id: child, path: summary.workflow.yaml}]`,
    inputsJson: '{"title":"Test","count":3}',
    invalid: '{"count":3}',
  },
])('allows inputs from included recipes with $inputsJson', async ({ recipe, inputsJson, invalid }) => {
  const start = vi.fn((_req: api.StartRunRequest) => ({ run }));
  open({
    listWorkflows: () => ({ workflows: [{ ...workflow, recipe, enabled: false }] }),
    startRun: start,
    getRun: () => ({ run }),
  });
  await click('Run');
  const inputs = await screen.findByLabelText('Inputs (JSON)');
  expect(screen.getByText(/Add any inputs declared by included recipes/)).toBeVisible();
  fireEvent.change(inputs, { target: { value: invalid } });
  await dialogButton('Start run');
  expect(await screen.findByRole('alert')).toBeVisible();
  expect(start).not.toHaveBeenCalled();
  fireEvent.change(inputs, { target: { value: inputsJson } });
  await dialogButton('Start run');
  await waitFor(() => expect(start).toHaveBeenCalledOnce());
  expect(start.mock.calls[0][0]).toMatchObject({ inputsJson, revision: 'v1' });
});

it('checks inputs, retries a manual start with one request ID and opens run details', async () => {
  const start = vi
    .fn((_req: api.StartRunRequest) => ({ run }))
    .mockImplementationOnce(() => {
      throw new ConnectError('Unavailable', Code.Unavailable);
    });
  const get = vi.fn((_req: api.GetRunRequest) => ({ run }));
  open({ startRun: start, getRun: get });
  await click('Run');
  const inputs = await screen.findByLabelText('Inputs (JSON)');
  for (const value of ['{}', '{"title":"Test","extra":true}']) {
    fireEvent.change(inputs, { target: { value } });
    await dialogButton('Start run');
    expect(await screen.findByRole('alert')).toHaveTextContent(/exactly these keys/);
    expect(start).not.toHaveBeenCalled();
  }
  fireEvent.change(inputs, { target: { value: '{"title":"Test"}' } });
  await dialogButton('Start run');
  await screen.findByText('Unavailable');
  await dialogButton('Start run');
  expect(await screen.findByText('Private draft')).toBeVisible();
  expect(start.mock.calls[0][0]).toMatchObject({
    name: 'summarize',
    revision: 'v1',
    inputsJson: '{"title":"Test"}',
    requestId: expect.stringMatching(/^[a-f0-9-]{36}$/),
  });
  expect(start.mock.calls[1][0]).toEqual(start.mock.calls[0][0]);
  expect(get.mock.calls[0][0].id).toBe('run-1');
  fireEvent.click(screen.getByText(/analyze/));
  expect(screen.getByText('Session session-1')).toBeVisible();
  expect(screen.getByText('Step output')).toBeVisible();
});

it.each([
  ['running', 'Pause', 'pause'],
  ['paused', 'Resume', 'resume'],
  ['failed', 'Resume', 'resume'],
  ['approval', 'Approve', 'approve'],
  ['approval', 'Reject', 'reject'],
  ['publication', 'Approve and publish', 'publish'],
  ['publication', 'Reject', 'reject'],
  ['waiting', 'Respond', 'respond'],
])('requires a confirmed %s decision for %s', async (status, label, action) => {
  const current = { ...run, status };
  const control = vi.fn((_req: api.ControlRunRequest) => ({ run: { ...current, status: 'completed' } }));
  open({ listRuns: () => ({ runs: [current] }), getRun: () => ({ run: current }), controlRun: control });
  await click(label);
  const dialog = within(await screen.findByRole('dialog'));
  expect(dialog.getByText('decision-1')).toBeVisible();
  const warnings = dialog.queryAllByText('Check the failure and reconcile uncertain sessions before resuming.');
  expect(warnings).toHaveLength(status === 'failed' ? 1 : 0);
  if (action === 'publish') {
    expect(dialog.getByText('Private draft')).toBeVisible();
    expect(dialog.getByText(run.subject)).toBeVisible();
    await dialogButton('Cancel');
    await click(label);
  }
  if (action === 'respond') fireEvent.change(dialog.getByLabelText('Response'), { target: { value: 'Done' } });
  expect(control).not.toHaveBeenCalled();
  await dialogButton('Confirm ' + label.toLowerCase());
  await waitFor(() => expect(control).toHaveBeenCalledOnce());
  expect(control.mock.calls[0][0]).toMatchObject({
    id: run.id,
    action,
    revision: 'decision-1',
    value: action === 'respond' ? 'Done' : '',
  });
});

it('never offers a response for an external watch or keeps a stale publication confirmation', async () => {
  let current = run;
  const control = vi.fn(() => ({ run }));
  const queries = open({
    listRuns: () => ({ runs: [current] }),
    getRun: () => ({ run: current }),
    controlRun: control,
  });
  await click('Approve and publish');
  await screen.findByRole('dialog');
  current = { ...run, status: 'waiting', decisionRevision: '' };
  await queries.invalidateQueries();
  expect(await screen.findByText('Waiting for an external signal.')).toBeVisible();
  expect(screen.queryByRole('dialog')).toBeNull();
  expect(screen.queryByRole('button', { name: 'Respond' })).toBeNull();
  expect(control).not.toHaveBeenCalled();
});
