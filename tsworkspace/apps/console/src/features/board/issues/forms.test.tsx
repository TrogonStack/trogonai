import { create, fromJson, type JsonObject, type JsonValue } from '@bufbuild/protobuf';
import { fireEvent, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { board } from '@trogonai/proto';
import { describe, expect, it, vi } from 'vitest';

import { initialDraft, parseArtifactRefs, readAnswer, uploadProblem } from './form-answers';
import { FormsDialog } from './forms';
import { issue, renderWithClient, type FakeClient } from './test-support';

// The definition the Board page's forms browser test publishes, plus an artifact-reference question.
const definition = {
  id: 'browser-report',
  revision: '4',
  name: 'Browser report',
  channel: 'eng',
  description: 'Report a browser problem.',
  defaultTitle: 'Filed from browser form',
  elements: [
    { instructions: 'Tell us what you saw.' },
    { question: { id: 'details', label: 'Report details', required: true, textarea: {} } },
    {
      question: {
        id: 'audience',
        label: 'Audience',
        select: { values: ['engineering', 'support'] },
        defaultAnswer: { choice: 'engineering' },
      },
    },
    { question: { id: 'files', label: 'Supporting files', required: true, upload: {} } },
    {
      question: {
        id: 'checks',
        label: 'Checks',
        multiSelect: { options: ['reproduced', 'verified'], requiredOptions: ['verified'] },
      },
    },
    { question: { id: 'evidence', label: 'Evidence', description: 'Related artifacts.', artifacts: {} } },
  ],
};

const form = (value: object = definition) => fromJson(board.IssueFormDefinitionSchema, value as JsonValue);

function setup(overrides: FakeClient = {}, forms = [form()]) {
  const onCreated = vi.fn();
  const onOpenChange = vi.fn();
  const client: FakeClient = {
    listIssueForms: vi.fn(async () => create(board.IssueFormsSchema, { forms })),
    submitIssueForm: vi.fn(async () => issue(9n, 'Filed from browser form')),
    saveIssueForm: vi.fn(async (request: board.SaveIssueFormRequest) => request.form),
    deleteIssueForm: vi.fn(async () => create(board.DeletedIssueFormSchema, {})),
    ...overrides,
  };
  renderWithClient(<FormsDialog boardId="brd" open onOpenChange={onOpenChange} onCreated={onCreated} />, client);
  return { client, onCreated, onOpenChange };
}

const submitted = (client: FakeClient) =>
  (vi.mocked(client.submitIssueForm!).mock.calls[0] as unknown[])[0] as board.SubmitIssueFormRequest;

async function openForm() {
  await userEvent.click(await screen.findByRole('button', { name: 'Use Browser report' }));
  return screen.getByRole('form', { name: 'Submit Browser report' });
}

describe('FormsDialog', () => {
  it('fills a form with its defaults and submits every answer type', async () => {
    const { client, onCreated } = setup();
    expect(await screen.findByText('Report a browser problem.')).toBeInTheDocument();
    const filled = await openForm();
    expect(within(filled).getByText('Tell us what you saw.')).toBeInTheDocument();
    expect(within(filled).getByLabelText('Issue title (required)')).toHaveValue('Filed from browser form');
    expect(within(filled).getByLabelText('Audience')).toHaveValue('engineering');
    expect(within(filled).getByText(/Up to eight files per issue/)).toBeInTheDocument();
    await userEvent.type(within(filled).getByLabelText('Report details (required)'), 'The integration completed.');
    await userEvent.click(within(filled).getByRole('checkbox', { name: /verified/ }));
    const payload = new Uint8Array([0, 255, 129, 60, 33, 127]);
    await userEvent.upload(
      within(filled).getByLabelText('Supporting files (required)'),
      new File([payload], 'résumé Ω.html', { type: 'text/html' }),
    );
    const evidence = within(filled).getByLabelText('Evidence');
    expect(evidence).toHaveAttribute('placeholder', 'One issue ID and artifact number per line, separated by a space');
    await userEvent.type(evidence, 'iss-1 2{enter}  iss-4   7  ');
    await userEvent.click(within(filled).getByRole('button', { name: 'Create issue' }));
    await waitFor(() => expect(client.submitIssueForm).toHaveBeenCalledTimes(1));
    const request = submitted(client);
    expect(request).toMatchObject({ boardId: 'brd', id: 'browser-report', formRevision: 4n });
    expect(request.title).toBe('Filed from browser form');
    expect(request.idempotencyKey).toMatch(/^form-/);
    const { answers } = request;
    expect(answers.details?.value).toEqual({ case: 'text', value: 'The integration completed.' });
    expect(answers.audience?.value).toEqual({ case: 'choice', value: 'engineering' });
    expect(answers.checks?.value.case).toBe('choices');
    expect(answers.checks?.value.value).toMatchObject({ values: ['verified'] });
    const uploads = answers.files?.value;
    expect(uploads?.case).toBe('uploads');
    if (uploads?.case !== 'uploads') throw new Error('no uploads');
    expect(uploads.value.values[0]?.name).toBe('résumé Ω.html');
    expect([...uploads.value.values[0]!.content]).toEqual([...payload]);
    const artifacts = answers.evidence?.value;
    if (artifacts?.case !== 'artifacts') throw new Error('no artifacts');
    expect(artifacts.value.values.map((ref) => [ref.issueId, ref.number])).toEqual([
      ['iss-1', 2n],
      ['iss-4', 7n],
    ]);
    await waitFor(() => expect(onCreated).toHaveBeenCalled());
  });

  it('blocks a submission with a malformed artifact reference', async () => {
    const { client } = setup();
    const filled = await openForm();
    await userEvent.type(within(filled).getByLabelText('Report details (required)'), 'x');
    await userEvent.click(within(filled).getByRole('checkbox', { name: /verified/ }));
    await userEvent.upload(within(filled).getByLabelText('Supporting files (required)'), new File(['a'], 'a.txt'));
    await userEvent.type(within(filled).getByLabelText('Evidence'), 'iss-1 zero');
    await userEvent.click(within(filled).getByRole('button', { name: 'Create issue' }));
    expect(await within(filled).findByText('Enter an issue ID and artifact number for Evidence')).toBeInTheDocument();
    expect(client.submitIssueForm).not.toHaveBeenCalled();
  });

  it('requires required questions and options before submitting', async () => {
    const { client } = setup();
    const filled = await openForm();
    await userEvent.click(within(filled).getByRole('button', { name: 'Create issue' }));
    expect(await within(filled).findByText('Answer Report details')).toBeInTheDocument();
    await userEvent.type(within(filled).getByLabelText('Report details (required)'), 'x');
    await userEvent.click(within(filled).getByRole('button', { name: 'Create issue' }));
    expect(await within(filled).findByText('Answer Supporting files')).toBeInTheDocument();
    await userEvent.upload(within(filled).getByLabelText('Supporting files (required)'), new File(['a'], 'a.txt'));
    await userEvent.click(within(filled).getByRole('button', { name: 'Create issue' }));
    expect(await within(filled).findByText('Check verified for Checks')).toBeInTheDocument();
    expect(client.submitIssueForm).not.toHaveBeenCalled();
  });

  it('limits the files of every upload question together', async () => {
    const { client } = setup();
    const filled = await openForm();
    await userEvent.upload(
      within(filled).getByLabelText('Supporting files (required)'),
      new File([new Uint8Array(256 * 1024 + 1)], 'big.bin'),
    );
    await userEvent.click(within(filled).getByRole('button', { name: 'Create issue' }));
    expect(await within(filled).findByText('Each file must be 256 KiB or smaller.')).toBeInTheDocument();
    expect(client.submitIssueForm).not.toHaveBeenCalled();
  });

  it('publishes a form under the ID entered beside its definition', async () => {
    const { client } = setup({}, []);
    expect(await screen.findByText('No issue forms are available on this board.')).toBeInTheDocument();
    await userEvent.click(screen.getByRole('button', { name: 'Publish new form' }));
    await userEvent.type(screen.getByLabelText('Form ID'), 'bad id');
    await userEvent.click(screen.getByRole('button', { name: 'Publish form' }));
    expect(await screen.findByText(/Enter a form ID/)).toBeInTheDocument();
    await userEvent.clear(screen.getByLabelText('Form ID'));
    await userEvent.type(screen.getByLabelText('Form ID'), 'browser-report');
    const source = screen.getByLabelText('Form definition (JSON)');
    fireEvent.change(source, { target: { value: JSON.stringify({ ...definition, id: 'ignored', revision: '0' }) } });
    await userEvent.click(screen.getByRole('button', { name: 'Publish form' }));
    await waitFor(() => expect(client.saveIssueForm).toHaveBeenCalled());
    const request = (vi.mocked(client.saveIssueForm!).mock.calls[0] as unknown[])[0] as board.SaveIssueFormRequest;
    expect(request.id).toBe('browser-report');
    expect(request.form?.id).toBe('browser-report');
    expect(request.ifRevision).toBe(0n);
    const question = request.form?.elements[5]?.element;
    expect(question?.case === 'question' && question.value.input.case).toBe('artifacts');
  });

  it('edits a form at its revision with a fixed ID, and deletes it after confirmation', async () => {
    const { client } = setup();
    await userEvent.click(await screen.findByRole('button', { name: 'Edit Browser report' }));
    expect(screen.getByLabelText('Form ID')).toBeDisabled();
    const source = screen.getByLabelText('Form definition (JSON)') as HTMLTextAreaElement;
    const current = JSON.parse(source.value) as Record<string, unknown>;
    expect(current.id).toBeUndefined();
    fireEvent.change(source, { target: { value: JSON.stringify({ ...current, name: 'Revised browser report' }) } });
    await userEvent.click(screen.getByRole('button', { name: 'Save changes' }));
    await waitFor(() => expect(client.saveIssueForm).toHaveBeenCalled());
    const request = (vi.mocked(client.saveIssueForm!).mock.calls[0] as unknown[])[0] as board.SaveIssueFormRequest;
    expect(request).toMatchObject({ id: 'browser-report', ifRevision: 4n });
    expect(request.form?.name).toBe('Revised browser report');
    await userEvent.click(await screen.findByRole('button', { name: 'Delete Browser report' }));
    await userEvent.click(screen.getByRole('button', { name: 'Confirm deletion' }));
    await waitFor(() =>
      expect(client.deleteIssueForm).toHaveBeenCalledWith(
        expect.objectContaining({ boardId: 'brd', id: 'browser-report', ifRevision: 4n }),
      ),
    );
  });
});

describe('form answers', () => {
  const question = (value: object) => fromJson(board.IssueFormQuestionSchema, value as JsonValue);

  it('rejects a stale select default until it is cleared or replaced with a current option', async () => {
    const audience = question({
      id: 'audience',
      label: 'Audience',
      select: { values: ['support'] },
      defaultAnswer: { choice: 'engineering' },
    });
    const draft = initialDraft(audience);
    await expect(readAnswer(audience, draft)).rejects.toThrow('Choose a valid option for Audience');
    await expect(readAnswer(audience, { ...draft, choice: '' })).resolves.toBeUndefined();
    await expect(readAnswer(audience, { ...draft, choice: 'support' })).resolves.toMatchObject({
      value: { case: 'choice', value: 'support' },
    });
  });

  it('parses artifact references like the Board page', () => {
    expect(parseArtifactRefs('E', '  ')).toBeUndefined();
    expect(parseArtifactRefs('E', 'a 1\r\nb 20')?.map((ref) => [ref.issueId, ref.number])).toEqual([
      ['a', 1n],
      ['b', 20n],
    ]);
    for (const bad of ['a', 'a 0', 'a 01', 'a -1', 'a 1 extra', 'a 1.5'])
      expect(() => parseArtifactRefs('E', bad)).toThrow('Enter an issue ID and artifact number for E');
  });

  it('prefills artifact defaults and omits empty optional answers', async () => {
    const refs = question({
      id: 'e',
      label: 'E',
      artifacts: {},
      defaultAnswer: { artifacts: { values: [{ issueId: 'iss-1', number: '3' }] } },
    });
    expect(initialDraft(refs).artifacts).toBe('iss-1 3');
    expect(await readAnswer(refs, { ...initialDraft(refs), artifacts: '' })).toBeUndefined();
    await expect(readAnswer({ ...refs, required: true }, { ...initialDraft(refs), artifacts: '' })).rejects.toThrow(
      'Answer E',
    );
  });

  it('checks upload limits across files', () => {
    expect(uploadProblem(Array.from({ length: 9 }, () => ({ size: 1 })))).toMatch(/up to eight files/);
    expect(uploadProblem([{ size: 300 * 1024 }, { size: 1 }])).toMatch(/256 KiB/);
    expect(uploadProblem([{ size: 200 * 1024 }, { size: 200 * 1024 }, { size: 200 * 1024 }])).toMatch(/512 KiB/);
    expect(uploadProblem([{ size: 1 }])).toBeUndefined();
  });
});

const report: JsonObject & { id: string } = {
  id: 'browser-report',
  name: 'Report',
  channel: 'eng',
  labels: ['Billing'],
  triage: { enabled: true, rules: [{ id: 'billing', label: 'Billing', reviewer: 'owner' }] },
  defaultTitle: 'Filed from form',
  elements: [
    { instructions: 'Include a reproduction.' },
    { question: { id: 'summary', label: 'Summary', text: {} } },
    { question: { id: 'details', label: 'Report details', required: true, textarea: {} } },
    { question: { id: 'audience', label: 'Audience', select: { values: ['engineering', 'support'] } } },
    { question: { id: 'files', label: 'Supporting files', required: true, upload: {} } },
    {
      question: {
        id: 'checks',
        label: 'Checks',
        multiSelect: { options: ['reproduced', 'verified'], requiredOptions: ['verified'] },
      },
    },
  ],
};
const click = async (name: string) => userEvent.click(await screen.findByRole('button', { name }));
const reportForm = fromJson(board.IssueFormDefinitionSchema, { ...report, revision: '6' });

it('publishes JSON, edits the listed form and confirms removal at the latest revision', async () => {
  let forms: board.IssueFormDefinition[] = [];
  const saveIssueForm = vi.fn(async (request: board.SaveIssueFormRequest) => {
    forms = [create(board.IssueFormDefinitionSchema, { ...request.form!, revision: request.ifRevision + 1n })];
    return forms[0];
  });
  const deleteIssueForm = vi.fn(async () => {
    forms = [];
  });
  renderWithClient(<FormsDialog boardId="brd" open onOpenChange={vi.fn()} onCreated={vi.fn()} />, {
    listIssueForms: async () => ({ forms }),
    saveIssueForm,
    deleteIssueForm,
  });
  expect(await screen.findByText('No issue forms are available on this board.')).toBeVisible();
  await click('Publish new form');
  await userEvent.type(screen.getByLabelText('Form ID'), report.id);
  const source = screen.getByLabelText('Form definition (JSON)');
  fireEvent.change(source, { target: { value: '{' } });
  await click('Publish form');
  expect(await screen.findByRole('alert')).toBeVisible();
  expect(saveIssueForm).not.toHaveBeenCalled();
  fireEvent.change(source, { target: { value: JSON.stringify(report) } });
  await click('Publish form');
  await click('Edit Report');
  expect(saveIssueForm.mock.calls[0]![0]).toMatchObject({
    boardId: 'brd',
    id: report.id,
    ifRevision: 0n,
    form: {
      channel: 'eng',
      triage: { enabled: true, rules: [{ id: 'billing', label: 'Billing', reviewer: 'owner' }] },
    },
  });
  expect(screen.getByLabelText('Form ID')).toHaveValue(report.id);
  const edit = screen.getByLabelText<HTMLTextAreaElement>('Form definition (JSON)');
  expect(JSON.parse(edit.value)).toMatchObject({ name: 'Report', channel: 'eng' });
  fireEvent.change(edit, { target: { value: JSON.stringify({ ...report, name: 'Revised' }) } });
  await click('Save changes');
  await click('Delete Revised');
  expect(saveIssueForm.mock.calls[1]![0].ifRevision).toBe(1n);
  expect(deleteIssueForm).not.toHaveBeenCalled();
  await click('Confirm deletion');
  expect(await screen.findByText('No issue forms are available on this board.')).toBeVisible();
  expect(deleteIssueForm).toHaveBeenCalledWith({ boardId: 'brd', id: report.id, ifRevision: 2n });
});

it('submits answers and binary uploads, retries unchanged input safely and opens the created issue', async () => {
  const created = issue(4n, 'Filed from form');
  const onCreated = vi.fn();
  const submitIssueForm = vi.fn().mockRejectedValueOnce(new Error('Try again')).mockResolvedValue(created);
  renderWithClient(<FormsDialog boardId="brd" open onOpenChange={vi.fn()} onCreated={onCreated} />, {
    listIssueForms: async () => ({ forms: [reportForm] }),
    submitIssueForm,
  });
  await click('Use Report');
  expect(screen.getByText('Include a reproduction.')).toBeVisible();
  expect(screen.getByLabelText('Issue title (required)')).toHaveValue('Filed from form');
  await userEvent.type(screen.getByLabelText('Summary'), 'Timeout');
  await userEvent.type(screen.getByLabelText(/Report details/), 'Slow query');
  await userEvent.selectOptions(screen.getByLabelText('Audience'), 'engineering');
  await userEvent.click(screen.getByLabelText(/verified/));
  const input = screen.getByLabelText(/Supporting files/);
  await userEvent.upload(input, new File([new Uint8Array(262145)], 'large'));
  await click('Create issue');
  expect(await screen.findByRole('alert')).toHaveTextContent('256 KiB');
  expect(submitIssueForm).not.toHaveBeenCalled();
  const bytes = new Uint8Array([0, 255, 129, 60, 33, 127]);
  const file = Object.assign(new File([bytes], 'résumé Ω.html'), { arrayBuffer: async () => bytes.buffer });
  await userEvent.upload(input, file);
  await click('Create issue');
  await screen.findByText(/Try again/);
  await click('Create issue');
  await waitFor(() => expect(onCreated).toHaveBeenCalledWith(created));
  const request = submitIssueForm.mock.calls[0]![0];
  expect(request).toMatchObject({
    boardId: 'brd',
    id: report.id,
    formRevision: 6n,
    title: 'Filed from form',
    idempotencyKey: expect.any(String),
    answers: {
      summary: { value: { case: 'text', value: 'Timeout' } },
      details: { value: { case: 'text', value: 'Slow query' } },
      audience: { value: { case: 'choice', value: 'engineering' } },
      checks: { value: { case: 'choices', value: { values: ['verified'] } } },
      files: { value: { case: 'uploads', value: { values: [{ name: 'résumé Ω.html', content: bytes }] } } },
    },
  });
  expect(submitIssueForm.mock.calls[1]![0]).toEqual(request);
});

it.each([
  [9, 1, 'eight files'],
  [3, 180000, '512 KiB'],
] as const)('blocks %i uploads above the form limits', async (count, size, reason) => {
  const submitIssueForm = vi.fn();
  renderWithClient(<FormsDialog boardId="brd" open onOpenChange={vi.fn()} onCreated={vi.fn()} />, {
    listIssueForms: async () => ({ forms: [reportForm] }),
    submitIssueForm,
  });
  await click('Use Report');
  await userEvent.upload(
    screen.getByLabelText(/Supporting files/),
    Array.from({ length: count }, (_, i) => new File([new Uint8Array(size)], String(i))),
  );
  await click('Create issue');
  expect(await screen.findByRole('alert')).toHaveTextContent(reason);
  expect(submitIssueForm).not.toHaveBeenCalled();
});

it('shows descriptions, body and hints, prefills defaults and enforces title, answers and required choices', async () => {
  const guided = fromJson(board.IssueFormDefinitionSchema, {
    id: 'guided',
    revision: '2',
    name: 'Guided report',
    description: 'Report a production fault.',
    body: 'Filed through the guided form.',
    defaultTitle: '',
    elements: [
      {
        question: {
          id: 'summary',
          label: 'Summary',
          description: 'One line, please.',
          required: true,
          text: {},
          defaultAnswer: { text: 'It broke' },
        },
      },
      {
        question: {
          id: 'details',
          label: 'Report details',
          description: 'Steps to reproduce.',
          required: true,
          textarea: {},
        },
      },
      {
        question: {
          id: 'audience',
          label: 'Audience',
          description: 'Who should look first.',
          select: { values: ['engineering', 'support'] },
          defaultAnswer: { choice: 'engineering' },
        },
      },
      {
        question: {
          id: 'checks',
          label: 'Checks',
          description: 'Confirm before filing.',
          multiSelect: { options: ['reproduced', 'verified'], requiredOptions: ['verified'] },
          defaultAnswer: { choices: { values: ['reproduced'] } },
        },
      },
      { question: { id: 'files', label: 'Supporting files', description: 'Logs help.', upload: {} } },
    ],
  });
  const submitIssueForm = vi.fn(async (_request: board.SubmitIssueFormRequest) => issue(9n, 'Outage'));
  renderWithClient(<FormsDialog boardId="brd" open onOpenChange={vi.fn()} onCreated={vi.fn()} />, {
    listIssueForms: async () => create(board.IssueFormsSchema, { forms: [guided] }),
    submitIssueForm,
  });
  expect(await screen.findByText('Report a production fault.')).toBeVisible();
  await click('Use Guided report');
  expect(screen.getByText('Report a production fault.')).toBeVisible();
  expect(screen.getByText('Filed through the guided form.')).toBeVisible();
  expect(screen.getByLabelText(/Summary/)).toHaveValue('It broke');
  expect(screen.getByLabelText(/Summary/)).toHaveAccessibleDescription('One line, please.');
  expect(screen.getByLabelText(/Report details/)).toHaveAccessibleDescription('Steps to reproduce.');
  expect(screen.getByLabelText('Audience')).toHaveValue('engineering');
  expect(screen.getByText('Confirm before filing.')).toBeVisible();
  expect(screen.getByLabelText(/reproduced/)).toBeChecked();
  expect(screen.getByLabelText(/Supporting files/)).toHaveAccessibleDescription(
    'Logs help. Up to eight files per issue, 256 KiB per file and 512 KiB total.',
  );
  await click('Create issue');
  expect(await screen.findByText('Enter an issue title')).toBeVisible();
  await userEvent.type(screen.getByLabelText('Issue title (required)'), 'Outage');
  await click('Create issue');
  expect(await screen.findByText('Answer Report details')).toBeVisible();
  await userEvent.type(screen.getByLabelText(/Report details/), 'Restart the worker');
  await click('Create issue');
  expect(await screen.findByText('Check verified for Checks')).toBeVisible();
  expect(submitIssueForm).not.toHaveBeenCalled();
  await userEvent.click(screen.getByLabelText(/verified/));
  await click('Create issue');
  await waitFor(() => expect(submitIssueForm).toHaveBeenCalled());
  expect(submitIssueForm.mock.calls[0]![0]).toMatchObject({
    title: 'Outage',
    answers: {
      summary: { value: { case: 'text', value: 'It broke' } },
      details: { value: { case: 'text', value: 'Restart the worker' } },
      audience: { value: { case: 'choice', value: 'engineering' } },
      checks: { value: { case: 'choices', value: { values: ['reproduced', 'verified'] } } },
    },
  });
});

it('requires at least one option for a required multi-select', async () => {
  const picky = fromJson(board.IssueFormDefinitionSchema, {
    id: 'picky',
    revision: '1',
    name: 'Picky',
    defaultTitle: 'Filed',
    elements: [{ question: { id: 'area', label: 'Area', required: true, multiSelect: { options: ['api', 'web'] } } }],
  });
  const submitIssueForm = vi.fn(async () => issue(2n, 'Filed'));
  renderWithClient(<FormsDialog boardId="brd" open onOpenChange={vi.fn()} onCreated={vi.fn()} />, {
    listIssueForms: async () => create(board.IssueFormsSchema, { forms: [picky] }),
    submitIssueForm,
  });
  await click('Use Picky');
  await click('Create issue');
  expect(await screen.findByText('Choose at least one option for Area')).toBeVisible();
  await userEvent.click(screen.getByLabelText('web'));
  await click('Create issue');
  await waitFor(() => expect(submitIssueForm).toHaveBeenCalled());
});
