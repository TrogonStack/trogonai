import { create } from '@bufbuild/protobuf';
import { ConnectError, Code } from '@connectrpc/connect';
import { screen, waitFor } from '@testing-library/react';
import { board } from '@trogonai/proto';
import { describe, expect, it, vi } from 'vitest';

import { IssueLocationGate } from './location';
import { renderWithClient } from './test-support';

const at = (boardId: string, issueId: string, number = 7n) =>
  create(board.IssueLocationSchema, { boardId, issueId, number });

function gate(
  resolve: (request: board.ResolveIssueLocationRequest) => Promise<board.IssueLocation>,
  issueId = 'iss-7',
) {
  const onMoved = vi.fn();
  const resolveIssueLocation = vi.fn(resolve);
  renderWithClient(
    <IssueLocationGate boardId="brd" issueId={issueId} onMoved={onMoved}>
      <p>Issue shown</p>
    </IssueLocationGate>,
    { resolveIssueLocation },
  );
  return { onMoved, resolveIssueLocation };
}

describe('IssueLocationGate', () => {
  it('shows the issue where it already lives', async () => {
    const { onMoved, resolveIssueLocation } = gate(async () => at('brd', 'iss-7'));
    expect(await screen.findByText('Issue shown')).toBeInTheDocument();
    expect(resolveIssueLocation).toHaveBeenCalledWith({ boardId: 'brd', issueId: 'iss-7' }, expect.anything());
    expect(onMoved).not.toHaveBeenCalled();
  });

  it('moves an issue transferred to another board to its destination', async () => {
    const { onMoved } = gate(async () => at('brd-2', 'iss-90', 1n));
    await waitFor(() => expect(onMoved).toHaveBeenCalledTimes(1));
    expect(onMoved.mock.calls[0]![0]).toMatchObject({ boardId: 'brd-2', issueId: 'iss-90' });
    expect(screen.queryByText('Issue shown')).not.toBeInTheDocument();
  });

  it('moves an issue opened by its number to its ID', async () => {
    const { onMoved } = gate(async () => at('brd', 'iss-7'), '7');
    await waitFor(() => expect(onMoved).toHaveBeenCalledWith(expect.objectContaining({ issueId: 'iss-7' })));
  });

  it('leaves an unresolved issue to report its own error', async () => {
    const { onMoved } = gate(async () => {
      throw new ConnectError('issue not found', Code.NotFound);
    });
    expect(await screen.findByText('Issue shown')).toBeInTheDocument();
    expect(onMoved).not.toHaveBeenCalled();
  });
});
