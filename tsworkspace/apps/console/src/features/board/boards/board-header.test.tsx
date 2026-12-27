import { create } from '@bufbuild/protobuf';
import { screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { board } from '@trogonai/proto';
import { expect, it, vi } from 'vitest';

import { renderWithClient } from '../issues/test-support';
import { BoardHeader } from './board-header';

it('names the connected board and disconnects back to board selection', async () => {
  const getBoard = vi.fn(async () => create(board.BoardSchema, { id: 'brd-1', name: 'Platform' }));
  const onDisconnect = vi.fn();
  renderWithClient(<BoardHeader boardId="brd-1" onDisconnect={onDisconnect} />, { getBoard });
  const header = screen.getByRole('banner', { name: 'Connected board' });
  expect(header).toHaveTextContent('Connected to brd-1');
  expect(await screen.findByText('Platform')).toBeVisible();
  expect(header).toHaveTextContent('Connected to Platform brd-1');
  expect(getBoard).toHaveBeenCalledWith({ boardId: 'brd-1' }, expect.anything());
  await userEvent.click(screen.getByRole('button', { name: 'Disconnect' }));
  expect(onDisconnect).toHaveBeenCalledOnce();
});

it('keeps the board id and Disconnect when the board cannot be read', async () => {
  const getBoard = vi.fn(async () => {
    throw new Error('denied');
  });
  renderWithClient(<BoardHeader boardId="brd-1" onDisconnect={vi.fn()} />, { getBoard });
  await vi.waitFor(() => expect(getBoard).toHaveBeenCalled());
  expect(screen.getByRole('banner', { name: 'Connected board' })).toHaveTextContent('Connected to brd-1');
  expect(screen.getByRole('button', { name: 'Disconnect' })).toBeEnabled();
});
