import { create } from '@bufbuild/protobuf';
import { Code, ConnectError } from '@connectrpc/connect';
import { screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { board } from '@trogonai/proto';
import { describe, expect, it, vi } from 'vitest';

import { MetadataPicker } from './metadata-picker';
import { renderWithClient } from './test-support';

const label = (name: string) =>
  create(board.IssueMetadataSchema, {
    id: `label-${name}`,
    name,
    definition: { case: 'label', value: { color: '657a70' } },
  });
const milestone = (name: string, closed = false) =>
  create(board.IssueMetadataSchema, {
    id: `milestone-${name}`,
    name,
    definition: { case: 'milestone', value: { closed } },
  });
const catalog = (...entries: board.IssueMetadata[]) =>
  vi.fn(async () => create(board.IssueMetadataListSchema, { entries }));

const options = (name: string) =>
  Array.from((screen.getByLabelText(name) as HTMLSelectElement).options, (option) => option.textContent);

describe('MetadataPicker', () => {
  it('offers open milestones only and chooses one', async () => {
    const onChoose = vi.fn();
    renderWithClient(<MetadataPicker boardId="brd" kind="milestone" onChoose={onChoose} />, {
      listIssueMetadata: catalog(label('bug'), milestone('v1'), milestone('v0', true)),
    });
    await waitFor(() => expect(options('Existing milestone')).toEqual(['Existing milestone', 'v1']));
    await userEvent.selectOptions(screen.getByLabelText('Existing milestone'), 'v1');
    expect(onChoose).toHaveBeenCalledWith('v1');
  });

  it('creates a label with a color the server accepts and disables Create while saving', async () => {
    let finish: (value: board.IssueMetadata) => void = () => {};
    const saveIssueMetadata = vi.fn(
      () =>
        new Promise<board.IssueMetadata>((resolve) => {
          finish = resolve;
        }),
    );
    const onChoose = vi.fn();
    renderWithClient(<MetadataPicker boardId="brd" kind="label" onChoose={onChoose} />, {
      listIssueMetadata: catalog(),
      saveIssueMetadata,
    });
    await userEvent.type(screen.getByLabelText('New label name'), 'ui');
    await userEvent.click(screen.getByRole('button', { name: 'Create label' }));
    expect(screen.getByRole('button', { name: 'Create label' })).toBeDisabled();
    const request = (saveIssueMetadata.mock.calls[0] as unknown[])[0] as board.SaveIssueMetadataRequest;
    expect(request.ifRevision).toBe(0n);
    expect(request.entry?.definition).toEqual({ case: 'label', value: expect.objectContaining({ color: '6b7280' }) });
    expect(request.entry?.definition.value).toHaveProperty('color', expect.stringMatching(/^[0-9a-f]{6}$/));
    finish(label('ui'));
    await waitFor(() => expect(onChoose).toHaveBeenCalledWith('ui'));
    expect(screen.getByRole('button', { name: 'Create label' })).toBeEnabled();
  });

  it('reuses an open match instead of creating, and does not reuse a closed milestone', async () => {
    const onChoose = vi.fn();
    const saveIssueMetadata = vi.fn(async () => milestone('V0'));
    renderWithClient(<MetadataPicker boardId="brd" kind="milestone" onChoose={onChoose} />, {
      listIssueMetadata: catalog(milestone('v1'), milestone('v0', true)),
      saveIssueMetadata,
    });
    await waitFor(() => expect(options('Existing milestone')).toContain('v1'));
    await userEvent.type(screen.getByLabelText('New milestone name'), 'V1');
    await userEvent.click(screen.getByRole('button', { name: 'Create milestone' }));
    expect(onChoose).toHaveBeenLastCalledWith('v1');
    expect(saveIssueMetadata).not.toHaveBeenCalled();
    await userEvent.type(screen.getByLabelText('New milestone name'), 'V0');
    await userEvent.click(screen.getByRole('button', { name: 'Create milestone' }));
    await waitFor(() => expect(saveIssueMetadata).toHaveBeenCalled());
    await waitFor(() => expect(onChoose).toHaveBeenLastCalledWith('V0'));
  });

  it('leaves the picker out silently when reading the catalog is denied', async () => {
    const { container } = renderWithClient(<MetadataPicker boardId="brd" kind="label" onChoose={vi.fn()} />, {
      listIssueMetadata: vi.fn(async () => {
        throw new ConnectError('denied', Code.PermissionDenied);
      }),
    });
    await waitFor(() => expect(container.querySelector('details')).toBeNull());
    expect(screen.queryByRole('alert')).toBeNull();
  });

  it('reports any other catalog failure instead of the picker', async () => {
    renderWithClient(<MetadataPicker boardId="brd" kind="label" onChoose={vi.fn()} />, {
      listIssueMetadata: vi.fn(async () => {
        throw new ConnectError('catalog offline', Code.Unavailable);
      }),
    });
    expect(await screen.findByRole('alert')).toHaveTextContent('catalog offline');
    expect(screen.queryByText('Choose or create labels and milestones')).toBeNull();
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
