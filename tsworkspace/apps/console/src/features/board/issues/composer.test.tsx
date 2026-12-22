import { create } from '@bufbuild/protobuf';
import { focusManager } from '@tanstack/react-query';
import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { board } from '@trogonai/proto';
import { describe, expect, it, vi } from 'vitest';

import { BoardHeader } from '../boards/board-header';
import { Composer } from './composer';
import { renderWithClient, workflow } from './test-support';

function setup(
  getBoard = vi.fn(async () => create(board.BoardSchema, { id: 'brd', name: 'Main', channels: ['eng', 'ops'] })),
) {
  const listTenantIssueDefinitions = vi.fn(async (_request: board.ListTenantIssueDefinitionsRequest) =>
    create(board.TenantIssueDefinitionsSchema, {}),
  );
  const createIssue = vi.fn(async (_request: board.CreateIssueRequest) => create(board.IssueSchema, {}));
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

  it('shares one board load with the board header', async () => {
    const getBoard = vi.fn(async () => create(board.BoardSchema, { id: 'brd', name: 'Main', channels: ['eng'] }));
    renderWithClient(
      <>
        <BoardHeader boardId="brd" onDisconnect={() => {}} />
        <Composer boardId="brd" steps={workflow().steps} open onOpenChange={() => {}} onCreated={() => {}} />
      </>,
      { getBoard, listTenantIssueDefinitions: vi.fn(async () => create(board.TenantIssueDefinitionsSchema, {})) },
    );
    expect(await screen.findByLabelText('Channel')).toHaveValue('eng');
    expect(screen.getByText('Main')).toBeInTheDocument();
    expect(getBoard).toHaveBeenCalledOnce();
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
    expect(dialog.getByRole('status')).toHaveTextContent('Loading channels…');
    expect(dialog.queryByLabelText('Title')).toBeNull();
    resolve(create(board.BoardSchema, { id: 'brd', name: 'Main', channels: ['eng', 'ops'] }));
    await userEvent.type(await dialog.findByLabelText('Title'), 'Release');
    expect(dialog.getByLabelText('Channel')).toHaveValue('eng');
    expect(dialog.getByLabelText('Title')).toHaveValue('Release');
  });

  it('offers a retry after a channel lookup failure and accepts an empty channel list', async () => {
    const getBoard = vi
      .fn(async () => create(board.BoardSchema, { id: 'brd', channels: [] }))
      .mockRejectedValueOnce(new Error('Board unavailable'));
    setup(getBoard);
    const dialog = within(await screen.findByRole('dialog'));
    await dialog.findByText('Board unavailable');
    expect(dialog.queryByLabelText('Title')).toBeNull();
    await userEvent.click(dialog.getByRole('button', { name: 'Retry' }));
    expect(await dialog.findByLabelText('Channel')).toHaveValue('');
    expect(dialog.queryByText('Board unavailable')).toBeNull();
  });

  it('keeps a draft when refreshing the channels fails', async () => {
    const getBoard = vi.fn(async () => create(board.BoardSchema, { id: 'brd', channels: ['eng'] }));
    setup(getBoard);
    const dialog = within(await screen.findByRole('dialog'));
    await userEvent.type(await dialog.findByLabelText('Title'), 'Release');
    getBoard.mockRejectedValueOnce(new Error('Board unavailable'));
    try {
      focusManager.setFocused(false);
      focusManager.setFocused(true);
      await waitFor(() => expect(getBoard).toHaveBeenCalledTimes(2));
      expect(dialog.getByLabelText('Title')).toHaveValue('Release');
      expect(dialog.getByLabelText('Channel')).toHaveValue('eng');
    } finally {
      focusManager.setFocused(undefined);
    }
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
