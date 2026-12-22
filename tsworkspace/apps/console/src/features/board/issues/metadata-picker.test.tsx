import { create } from '@bufbuild/protobuf';
import { Code, ConnectError } from '@connectrpc/connect';
import { screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { board } from '@trogonai/proto';
import { describe, expect, it, vi } from 'vitest';

import { MetadataPicker } from './metadata-picker';
import { renderWithClient } from './test-support';

describe('MetadataPicker', () => {
  it('creates a label with a color Board accepts: six hex digits and no leading #', async () => {
    const saveIssueMetadata = vi.fn(async (request: board.SaveIssueMetadataRequest) => request.entry!);
    const onChoose = vi.fn();
    renderWithClient(<MetadataPicker boardId="brd" kind="label" onChoose={onChoose} />, {
      listIssueMetadata: vi.fn(async () => create(board.IssueMetadataListSchema, {})),
      saveIssueMetadata,
    });
    await userEvent.click(screen.getByText('Choose or create labels and milestones'));
    await userEvent.type(screen.getByLabelText('New label name'), 'triage');
    await userEvent.click(screen.getByRole('button', { name: 'Create label' }));
    await waitFor(() => expect(onChoose).toHaveBeenCalledWith('triage'));
    const definition = saveIssueMetadata.mock.calls[0]![0].entry!.definition;
    expect(definition.case).toBe('label');
    expect(definition.case === 'label' ? definition.value.color : undefined).toMatch(/^[0-9a-f]{6}$/i);
  });

  it('sends the same id for the resource and its entry, as Board requires', async () => {
    // Mirrors Board's rule: an entry id, when set, must equal the resource id.
    const saveIssueMetadata = vi.fn(async (request: board.SaveIssueMetadataRequest) => {
      if (request.entry!.id && request.entry!.id !== request.id) {
        throw new ConnectError('use the resource ID', Code.InvalidArgument);
      }
      return request.entry!;
    });
    const onChoose = vi.fn();
    renderWithClient(<MetadataPicker boardId="brd" kind="milestone" onChoose={onChoose} />, {
      listIssueMetadata: vi.fn(async () => create(board.IssueMetadataListSchema, {})),
      saveIssueMetadata,
    });
    await userEvent.click(screen.getByText('Choose or create labels and milestones'));
    await userEvent.type(screen.getByLabelText('New milestone name'), 'Beta');
    await userEvent.click(screen.getByRole('button', { name: 'Create milestone' }));
    await waitFor(() => expect(onChoose).toHaveBeenCalledWith('Beta'));
    expect(screen.queryByText('use the resource ID')).toBeNull();
  });
});
