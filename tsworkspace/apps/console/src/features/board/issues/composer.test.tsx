import { create } from '@bufbuild/protobuf';
import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { board } from '@trogonai/proto';
import { describe, expect, it, vi } from 'vitest';

import { Composer } from './composer';
import { renderWithClient, workflow } from './test-support';

function setup() {
  const listTenantIssueDefinitions = vi.fn(async (_request: board.ListTenantIssueDefinitionsRequest) =>
    create(board.TenantIssueDefinitionsSchema, {}),
  );
  const createIssue = vi.fn(async (_request: board.CreateIssueRequest) => create(board.IssueSchema, {}));
  const getBoard = vi.fn(async () => create(board.BoardSchema, { id: 'brd', name: 'Main', channels: ['eng', 'ops'] }));
  renderWithClient(
    <Composer boardId="brd" steps={workflow().steps} open onOpenChange={() => {}} onCreated={() => {}} />,
    { getBoard, listTenantIssueDefinitions, createIssue },
  );
  return { listTenantIssueDefinitions, createIssue };
}

describe('Composer', () => {
  it('defaults to the first board channel and suggests the others', async () => {
    const { createIssue } = setup();
    const dialog = within(await screen.findByRole('dialog'));
    await waitFor(() => expect(dialog.getByLabelText('Channel')).toHaveValue('eng'));
    const list = document.getElementById(dialog.getByLabelText('Channel').getAttribute('list') ?? '');
    expect([...(list?.querySelectorAll('option') ?? [])].map((option) => option.value)).toEqual(['eng', 'ops']);
    await userEvent.type(dialog.getByLabelText('Title'), 'Release');
    await userEvent.click(dialog.getByRole('button', { name: 'Create issue' }));
    await waitFor(() => expect(createIssue).toHaveBeenCalled());
    expect(createIssue.mock.calls[0]![0].channel).toBe('eng');
  });

  it('waits for the board channels before showing the form, so nothing typed is reset', async () => {
    let resolve: (value: board.Board) => void = () => {};
    const getBoard = vi.fn(() => new Promise<board.Board>((done) => (resolve = done)));
    renderWithClient(
      <Composer boardId="brd" steps={workflow().steps} open onOpenChange={() => {}} onCreated={() => {}} />,
      {
        getBoard,
        listTenantIssueDefinitions: vi.fn(async () => create(board.TenantIssueDefinitionsSchema, {})),
        createIssue: vi.fn(async () => create(board.IssueSchema, {})),
      },
    );
    const dialog = within(await screen.findByRole('dialog'));
    await waitFor(() => expect(getBoard).toHaveBeenCalled());
    expect(dialog.queryByLabelText('Title')).toBeNull();
    resolve(create(board.BoardSchema, { id: 'brd', name: 'Main', channels: ['eng', 'ops'] }));
    await userEvent.type(await dialog.findByLabelText('Title'), 'Release');
    expect(dialog.getByLabelText('Channel')).toHaveValue('eng');
    expect(dialog.getByLabelText('Title')).toHaveValue('Release');
  });

  it('announces the channel load and shows its failure instead of a form with no channels', async () => {
    let fail: (reason: Error) => void = () => {};
    const getBoard = vi
      .fn()
      .mockImplementationOnce(() => new Promise<board.Board>((_done, reject) => (fail = reject)))
      .mockImplementationOnce(async () => create(board.BoardSchema, { id: 'brd', name: 'Main', channels: ['eng'] }));
    renderWithClient(
      <Composer boardId="brd" steps={workflow().steps} open onOpenChange={() => {}} onCreated={() => {}} />,
      {
        getBoard,
        listTenantIssueDefinitions: vi.fn(async () => create(board.TenantIssueDefinitionsSchema, {})),
        createIssue: vi.fn(async () => create(board.IssueSchema, {})),
      },
    );
    const dialog = within(await screen.findByRole('dialog'));
    expect(await dialog.findByRole('status')).toHaveTextContent('Loading channels…');
    fail(new Error('board unavailable'));
    const alert = await dialog.findByRole('alert');
    expect(alert).toHaveTextContent('The board channels could not be loaded');
    expect(alert).toHaveTextContent('board unavailable');
    expect(dialog.queryByLabelText('Title')).toBeNull();
    await userEvent.click(dialog.getByRole('button', { name: 'Retry' }));
    await waitFor(() => expect(dialog.getByLabelText('Channel')).toHaveValue('eng'));
  });

  it('reloads shared definitions for the chosen channel', async () => {
    const { listTenantIssueDefinitions } = setup();
    const dialog = within(await screen.findByRole('dialog'));
    await waitFor(() =>
      expect(listTenantIssueDefinitions).toHaveBeenCalledWith(
        expect.objectContaining({ channel: 'eng' }),
        expect.anything(),
      ),
    );
    const channel = dialog.getByLabelText('Channel');
    await userEvent.clear(channel);
    await userEvent.type(channel, 'ops');
    await userEvent.tab();
    await waitFor(() =>
      expect(listTenantIssueDefinitions).toHaveBeenLastCalledWith(
        expect.objectContaining({ boardId: 'brd', channel: 'ops' }),
        expect.anything(),
      ),
    );
  });
});
