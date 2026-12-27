import { create } from '@bufbuild/protobuf';
import { act, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { board } from '@trogonai/proto';
import { expect, it, vi } from 'vitest';

import { CloneSection } from './issue-actions';
import { defaultSteps, issue, renderWithClient } from './test-support';

it.each(['before', 'after'])('ignores the old clone error %s preparing the new destination', async (timing) => {
  let rejectFirst!: (error: Error) => void;
  const first = new Promise<board.CloneIssueRequest>((_, reject) => (rejectFirst = reject));
  const prepareIssueClone = vi
    .fn()
    .mockReturnValueOnce(first)
    .mockResolvedValueOnce(
      create(board.CloneIssueRequestSchema, {
        sourceRevision: 3n,
        draft: { boardId: 'brd', title: 'Copy for ops', channel: 'ops' },
      }),
    );
  renderWithClient(
    <CloneSection boardId="brd" issue={issue(7n, 'Seven')} steps={defaultSteps()} onOpenIssue={vi.fn()} />,
    { prepareIssueClone },
  );
  const prepare = screen.getByRole('button', { name: 'Prepare clone' });
  await userEvent.click(prepare);
  expect(prepare).toBeDisabled();
  await userEvent.type(screen.getByLabelText('Destination channel'), 'ops');
  expect(prepare).toBeEnabled();
  const rejectOldTarget = async () => {
    await act(async () => {
      rejectFirst(new Error('Old destination unavailable'));
      await first.catch(() => {});
    });
    expect(screen.queryByText('Old destination unavailable')).not.toBeInTheDocument();
  };
  if (timing === 'before') await rejectOldTarget();
  await userEvent.click(prepare);
  expect(await screen.findByLabelText('Title')).toHaveValue('Copy for ops');
  expect(prepareIssueClone).toHaveBeenLastCalledWith(expect.objectContaining({ destinationChannel: 'ops' }));

  if (timing === 'after') await rejectOldTarget();
  expect(screen.getByLabelText('Title')).toHaveValue('Copy for ops');
});
