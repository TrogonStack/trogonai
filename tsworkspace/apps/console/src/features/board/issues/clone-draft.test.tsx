import { create } from '@bufbuild/protobuf';
import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { board } from '@trogonai/proto';
import { expect, it, vi } from 'vitest';

import { CloneSection } from './issue-actions';
import { multiField, singleField } from './model';
import { defId, optId, defaultSteps, issue, renderWithClient, type FakeClient } from './test-support';

const source = issue(7n, 'Seven', { channel: 'general' });

// The destination channel defines one shared type and a Tags field without the source's "legacy" tag.
const destination = create(board.TenantIssueDefinitionsSchema, {
  entries: [
    { id: defId.feature, name: 'Feature', definition: { case: 'issueType', value: {} } },
    {
      id: defId.tags,
      name: 'Tags',
      definition: {
        case: 'field',
        value: {
          pinUntyped: true,
          kind: { case: 'multiSelect', value: { options: [{ id: optId.web, name: 'Web' }] } },
        },
      },
    },
  ],
});

function prepared() {
  return create(board.CloneIssueRequestSchema, {
    boardId: 'brd',
    issueId: source.id,
    sourceRevision: 3n,
    draft: {
      boardId: 'other',
      title: 'Copy of Seven',
      channel: 'ops',
      tenantTypeId: defId.defect,
      tenantFields: {
        [defId.tags]: multiField([optId.web, optId.unavailable]),
        [defId.platforms]: multiField([optId.linux, optId.mac]),
      },
      fields: { Severity: singleField('high') },
    },
  });
}

function setup(overrides: FakeClient = {}) {
  const client: FakeClient = {
    prepareIssueClone: vi.fn(async () => prepared()),
    cloneIssue: vi.fn(async () => issue(11n, 'Copy of Seven', { id: 'iss-11' })),
    listTenantIssueDefinitions: vi.fn(async () => destination),
    listIssueMetadata: vi.fn(async () => create(board.IssueMetadataListSchema, {})),
    ...overrides,
  };
  const onOpenIssue = vi.fn();
  renderWithClient(
    <CloneSection boardId="brd" issue={source} steps={defaultSteps()} onOpenIssue={onOpenIssue} />,
    client,
  );
  return { client, onOpenIssue };
}

it('keeps clone values the destination does not define as editable choices', async () => {
  const { client, onOpenIssue } = setup();
  await userEvent.click(screen.getByRole('button', { name: 'Prepare clone' }));
  const draft = await screen.findByRole('form', { name: 'Issue draft' });
  await waitFor(() =>
    expect(client.listTenantIssueDefinitions).toHaveBeenCalledWith(
      expect.objectContaining({ boardId: 'other', channel: 'ops' }),
      expect.anything(),
    ),
  );
  expect(await within(draft).findByLabelText('Shared issue type')).toHaveDisplayValue(`${defId.defect} (unavailable)`);
  expect(within(draft).getByRole('checkbox', { name: `${optId.unavailable} (unavailable)` })).toBeChecked();
  expect(within(draft).getByRole('checkbox', { name: 'Web' })).toBeChecked();
  const platforms = within(draft).getByRole('listbox', { name: defId.platforms });
  expect(within(platforms).getByRole('checkbox', { name: `${optId.linux} (unavailable)` })).toBeChecked();
  expect(within(draft).getByLabelText('Severity')).toHaveDisplayValue('high (unavailable)');

  await userEvent.click(within(platforms).getByRole('checkbox', { name: `${optId.linux} (unavailable)` }));
  await userEvent.click(within(draft).getByRole('checkbox', { name: `${optId.unavailable} (unavailable)` }));
  await userEvent.click(within(draft).getByRole('button', { name: 'Create clone' }));

  await waitFor(() => expect(client.cloneIssue).toHaveBeenCalled());
  const request = vi.mocked(client.cloneIssue!).mock.calls[0]![0] as board.CloneIssueRequest;
  expect(request.draft).toMatchObject({ boardId: 'other', channel: 'ops', tenantTypeId: defId.defect });
  expect(request.draft?.tenantFields[defId.platforms]?.value).toMatchObject({
    case: 'multiSelect',
    value: { values: [optId.mac] },
  });
  expect(request.draft?.tenantFields[defId.tags]?.value).toMatchObject({
    case: 'multiSelect',
    value: { values: [optId.web] },
  });
  expect(request.draft?.fields.Severity?.value).toEqual({ case: 'singleSelect', value: 'high' });
  await waitFor(() => expect(onOpenIssue).toHaveBeenCalledWith('other', 'iss-11'));
});

it('ignores a clone proposal that arrives after the destination changed', async () => {
  let resolve: (request: board.CloneIssueRequest) => void = () => {};
  const prepareIssueClone = vi.fn(() => new Promise<board.CloneIssueRequest>((done) => (resolve = done)));
  setup({ prepareIssueClone });
  await userEvent.click(screen.getByRole('button', { name: 'Prepare clone' }));
  expect(prepareIssueClone).toHaveBeenCalledWith(
    expect.objectContaining({ destinationBoardId: 'brd', destinationChannel: 'general' }),
  );
  await userEvent.type(screen.getByLabelText('Destination channel'), '-ops');
  resolve(prepared());
  await new Promise((done) => setTimeout(done, 0));
  expect(screen.queryByRole('form', { name: 'Issue draft' })).not.toBeInTheDocument();
  expect(screen.getByRole('button', { name: 'Prepare clone' })).toBeEnabled();
});
