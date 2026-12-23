import { create } from '@bufbuild/protobuf';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { board } from '@trogonai/proto';
import { describe, expect, it, vi } from 'vitest';

import { BoardClientProvider } from '../context';
import { ArtifactsScreen } from './artifacts-screen';
import { fakeArtifactBoard } from './fake-board';

type Fake = ReturnType<typeof fakeArtifactBoard>;
const Kind = board.IssueArtifactKind;

function renderScreen(
  fake: Fake,
  props: {
    issueId?: string;
    artifact?: string;
    version?: string;
    onIssueChange?: (id: string | undefined) => void;
  } = {},
) {
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  return render(
    <QueryClientProvider client={queryClient}>
      <BoardClientProvider client={fake.client}>
        <ArtifactsScreen
          boardId="brd-1"
          issueId={props.issueId ?? 'iss-1'}
          artifact={props.artifact}
          version={props.version}
          onIssueChange={props.onIssueChange ?? (() => undefined)}
        />
      </BoardClientProvider>
    </QueryClientProvider>,
  );
}

const panel = async () => within(await screen.findByRole('region', { name: 'Issue artifacts' }));

async function create_(
  user: ReturnType<typeof userEvent.setup>,
  p: Awaited<ReturnType<typeof panel>>,
  fields: { type?: string; name: string; content: string; files?: File[] },
) {
  await user.click(p.getByRole('button', { name: 'Add artifact' }));
  if (fields.type) await user.selectOptions(p.getByLabelText('Type'), fields.type);
  await user.type(p.getByLabelText('Name'), fields.name);
  if (fields.content) {
    await user.click(p.getByLabelText('Content'));
    await user.paste(fields.content);
  }
  if (fields.files) await user.upload(p.getByLabelText('Attach images or videos'), fields.files);
  await user.click(p.getByRole('button', { name: 'Create artifact' }));
}

const png = () =>
  new File(
    [
      Uint8Array.from(
        atob('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+aSeUAAAAASUVORK5CYII='),
        (c) => c.charCodeAt(0),
      ),
    ],
    'screen.png',
    {
      type: 'image/png',
    },
  );

describe('ArtifactsScreen', () => {
  it('previews HTML as inert controls, edits it, and restores an earlier version', async () => {
    const user = userEvent.setup();
    const fake = fakeArtifactBoard();
    renderScreen(fake);
    const p = await panel();
    await p.findByText('No artifacts yet.');
    await create_(user, p, {
      type: 'HTML',
      name: 'Run report',
      content:
        '<h2>Build finished</h2><details><summary>Verification</summary><label><input type="checkbox">Reviewed</label></details><img src="https://artifact-preview.invalid/logo"><a href="https://artifact-preview.invalid/detail">Details</a>',
    });
    await user.click(await p.findByRole('button', { name: 'Run report · HTML' }));
    expect(document.querySelector('iframe')).toBeNull();
    await user.click(p.getByRole('button', { name: 'Preview' }));
    const frame = document.querySelector('iframe')!;
    expect(frame).toHaveAttribute('sandbox', '');
    expect(frame).toHaveAttribute('title', 'Run report preview');
    expect(frame).toHaveAttribute('referrerpolicy', 'no-referrer');
    const srcdoc = frame.getAttribute('srcdoc')!;
    expect(srcdoc).toContain('<h2>Build finished</h2>');
    expect(srcdoc).toContain('type="checkbox"');
    const parsed = new DOMParser().parseFromString(srcdoc, 'text/html');
    expect(parsed.querySelector('img, a, script, form, iframe')).toBeNull();
    expect(srcdoc).toContain("default-src 'none'");
    expect(p.getByRole('status')).toHaveTextContent('');
    await user.click(p.getByRole('button', { name: 'Source' }));
    expect(document.querySelector('iframe')).toBeNull();

    await user.click(p.getByRole('button', { name: 'Edit' }));
    await user.clear(p.getByLabelText('Name'));
    await user.type(p.getByLabelText('Name'), 'Verified report');
    await user.clear(p.getByLabelText('Content'));
    await user.paste('<button id="add" onclick="go()">Add one</button><script>1</script>');
    await user.click(p.getByRole('button', { name: 'Save artifact' }));
    await p.findByRole('button', { name: 'Verified report · HTML' });
    expect(fake.calls.update).toHaveBeenCalledWith(
      expect.objectContaining({ artifactNumber: 1n, ifRevision: 1n, name: 'Verified report' }),
    );
    expect(p.getByText(/<script>1<\/script>/)).toBeInTheDocument();
    await user.click(p.getByRole('button', { name: 'Preview' }));
    expect(p.getByRole('status')).toHaveTextContent(
      'Showing HTML controls. This server has script execution disabled.',
    );
    const controls = new DOMParser().parseFromString(
      document.querySelector('iframe')!.getAttribute('srcdoc')!,
      'text/html',
    );
    expect(controls.querySelector('script, [onclick]')).toBeNull();
    await user.click(p.getByRole('button', { name: 'Source' }));
    const link = new URL(p.getByRole('link', { name: 'Permalink' }).getAttribute('href')!);
    expect(link.pathname).toBe('/boards/brd-1/artifacts');
    expect(link.searchParams.get('issue')).toBe('iss-1');
    expect(link.searchParams.get('artifact')).toBe('1');

    await user.click(p.getByRole('button', { name: 'Version history' }));
    await user.click(await p.findByRole('button', { name: 'Version 1 · Run report' }));
    await user.click(await p.findByRole('button', { name: 'Restore this version' }));
    expect(fake.calls.restore).toHaveBeenCalledWith(
      expect.objectContaining({ artifactNumber: 1n, revision: 1n, ifRevision: 2n }),
    );
    expect(await p.findByRole('button', { name: 'Version 3 · Run report' })).toBeInTheDocument();
    expect(p.getByRole('button', { name: 'Run report · HTML' })).toBeInTheDocument();
  });

  it('renders a note as Markdown, reorders by move, and deletes after confirmation', async () => {
    const user = userEvent.setup();
    const fake = fakeArtifactBoard();
    fake.seed({ kind: Kind.EMBEDDED_HTML, name: 'Run report', body: '<p>x</p>' });
    renderScreen(fake);
    const p = await panel();
    await p.findByRole('button', { name: 'Run report · HTML' });
    await create_(user, p, { name: 'Checklist', content: '## Verify release\n\nUse **staging** before production.' });
    await user.click(await p.findByRole('button', { name: 'Checklist · Note' }));
    expect(await p.findByRole('heading', { name: 'Verify release' })).toBeInTheDocument();
    expect(p.getByText('staging').tagName).toBe('STRONG');

    await user.type(p.getByLabelText('Move before artifact number'), '1');
    await user.click(p.getByRole('button', { name: 'Move artifact' }));
    await waitFor(() => expect(fake.names()).toEqual(['Checklist', 'Run report']));
    expect(fake.calls.move).toHaveBeenCalledWith(
      expect.objectContaining({ artifactNumber: 2n, beforeNumber: 1n, ifOrder: expect.stringMatching(/^order-/) }),
    );
    await waitFor(() => {
      const rows = Array.from(document.querySelectorAll('button[aria-expanded]'));
      expect(rows.map((row) => row.textContent).filter((text) => / · (Note|HTML)$/.test(text ?? ''))).toEqual([
        'Checklist · Note',
        'Run report · HTML',
      ]);
    });

    await user.click(p.getByRole('button', { name: 'Delete' }));
    await user.click(await screen.findByRole('button', { name: 'Delete artifact' }));
    await waitFor(() => expect(p.queryByRole('button', { name: 'Checklist · Note' })).not.toBeInTheDocument());
    expect(fake.calls.delete).toHaveBeenCalledWith(expect.objectContaining({ artifactNumber: 2n, ifRevision: 1n }));
    await user.click(p.getByRole('button', { name: 'Run report · HTML' }));
    await user.click(p.getByRole('button', { name: 'Delete' }));
    await user.click(await screen.findByRole('button', { name: 'Delete artifact' }));
    expect(await p.findByText('No artifacts yet.')).toBeInTheDocument();
  });

  it('moves an artifact to the end of the list when no anchor is given, and by drag and drop', async () => {
    const user = userEvent.setup();
    const fake = fakeArtifactBoard();
    for (const name of ['One', 'Two', 'Three']) fake.seed({ kind: Kind.GENERIC, name, body: name });
    renderScreen(fake);
    const p = await panel();
    await user.click(await p.findByRole('button', { name: 'One · Note' }));
    await user.click(p.getByRole('button', { name: 'Move artifact' }));
    await waitFor(() => expect(fake.names()).toEqual(['Two', 'Three', 'One']));
    expect(fake.calls.move).toHaveBeenLastCalledWith(expect.objectContaining({ beforeNumber: undefined }));

    const three = await p.findByRole('button', { name: 'Three · Note' });
    const two = p.getByRole('button', { name: 'Two · Note' });
    const transfer = { setData: vi.fn() };
    const { fireEvent } = await import('@testing-library/react');
    fireEvent.dragStart(three, { dataTransfer: transfer });
    fireEvent.dragOver(two.closest('li')!, { dataTransfer: transfer });
    fireEvent.drop(two.closest('li')!, { dataTransfer: transfer });
    await waitFor(() => expect(fake.names()).toEqual(['Three', 'Two', 'One']));
    expect(fake.calls.move).toHaveBeenLastCalledWith(expect.objectContaining({ artifactNumber: 3n, beforeNumber: 2n }));
  });

  it('shows the original text of a note whose Markdown cannot render', async () => {
    const errors = vi.spyOn(console, 'error').mockImplementation(() => undefined);
    try {
      const user = userEvent.setup();
      renderScreen(fakeArtifactBoard());
      const p = await panel();
      await p.findByText('No artifacts yet.');
      const content = `${'>'.repeat(20_000)} too deep to render`;
      await create_(user, p, { name: 'Deep note', content });
      await user.click(await p.findByRole('button', { name: /^Deep note/ }));
      expect(await p.findByText(content)).toHaveProperty('tagName', 'PRE');
    } finally {
      errors.mockRestore();
    }
  });

  it('renders a plan with attachments and a video, and keeps old versions viewable', async () => {
    const user = userEvent.setup();
    const fake = fakeArtifactBoard();
    renderScreen(fake);
    const p = await panel();
    await p.findByText('No artifacts yet.');
    const original = [
      '# Release steps',
      '',
      '- [x] Review the runbook',
      '- [ ] Notify the team',
      '',
      '| Owner | Status |',
      '| --- | --- |',
      '| Ada | Ready |',
      '',
      '[Release guide](https://example.org/guide)',
      '',
      '![Deployment diagram](https://artifact-preview.invalid/diagram.png)',
      '',
      '![Release screenshot](./screen.png)',
      '',
      '```text',
      'publish --dry-run',
      '```',
      '',
      'Example markup: <button>Publish</button>.',
    ].join('\n');
    await create_(user, p, { type: 'Plan', name: 'Release plan', content: original, files: [png()] });
    expect(fake.calls.create.mock.calls[0]![0].attachments[0]).toMatchObject({ name: 'screen.png' });
    await user.click(await p.findByRole('button', { name: 'Release plan · Plan' }));
    const article = within(document.querySelector('.artifact-markdown') as HTMLElement);
    expect(await article.findByRole('heading', { name: 'Release steps' })).toBeInTheDocument();
    expect(article.getByRole('checkbox', { name: 'Review the runbook' })).toBeChecked();
    expect(article.getByRole('checkbox', { name: 'Notify the team' })).toBeDisabled();
    expect(article.getByRole('cell', { name: 'Ready' })).toBeInTheDocument();
    expect(article.getByRole('link', { name: 'Release guide' })).toHaveAttribute('href', 'https://example.org/guide');
    expect(document.querySelector('pre code')?.textContent).toBe('publish --dry-run\n');
    expect(article.getByText('Deployment diagram')).toBeInTheDocument();
    expect(article.queryByRole('button')).not.toBeInTheDocument();
    const shot = await article.findByAltText('Release screenshot');
    await waitFor(() => expect(shot.getAttribute('src')).toMatch(/^data:image\/png;base64,/));
    expect(article.queryByAltText('Deployment diagram')).not.toBeInTheDocument();

    await user.click(p.getByRole('button', { name: 'Edit' }));
    expect(p.getByLabelText('Content')).toHaveValue(original);
    expect(p.queryByLabelText('Type')).not.toBeInTheDocument();
    await user.clear(p.getByLabelText('Name'));
    await user.type(p.getByLabelText('Name'), 'Published plan');
    await user.clear(p.getByLabelText('Content'));
    await user.paste('## Published');
    const webm = new File([new Uint8Array([26, 69, 223, 163])], 'demo.webm', { type: 'video/webm' });
    await user.upload(p.getByLabelText('Attach images or videos'), webm);
    await user.click(p.getByRole('button', { name: 'Save artifact' }));
    await p.findByRole('button', { name: 'Published plan · Plan' });
    expect(await p.findByRole('heading', { name: 'Published' })).toBeInTheDocument();
    const video = await waitFor(() => {
      const found = document.querySelector('.artifact-markdown video[controls]');
      expect(found).not.toBeNull();
      return found as HTMLVideoElement;
    });
    await waitFor(() => expect(video.getAttribute('src')).toMatch(/^data:video\/webm;base64,/));

    await user.click(p.getByRole('button', { name: 'Version history' }));
    await user.click(await p.findByRole('button', { name: 'Version 1 · Release plan' }));
    expect(await p.findByText(/^Version 1 · ada/)).toBeInTheDocument();
    const versionLink = new URL(p.getByRole('link', { name: 'Version permalink' }).getAttribute('href')!);
    expect(versionLink.searchParams.get('version')).toBe('1');
    expect(await p.findAllByRole('heading', { name: 'Release steps' })).toHaveLength(1);
    await user.click(p.getByRole('button', { name: 'Restore this version' }));
    await p.findByRole('button', { name: 'Version 3 · Release plan' });
    await user.click(await p.findByRole('button', { name: 'Release plan · Plan' }));
    await waitFor(() => expect(document.querySelectorAll('.artifact-markdown video')).toHaveLength(0));
  });

  it('shows a link artifact as a new-tab anchor and unsafe links as text', async () => {
    const user = userEvent.setup();
    const fake = fakeArtifactBoard();
    fake.seed({ kind: Kind.LINK, name: 'Team runbook', body: 'https://artifact-preview.invalid/runbook' });
    fake.seed({ kind: Kind.LINK, name: 'Odd', body: 'javascript:alert(1)' });
    renderScreen(fake);
    const p = await panel();
    await user.click(await p.findByRole('button', { name: 'Team runbook · Link' }));
    const link = p.getByRole('link', { name: 'https://artifact-preview.invalid/runbook' });
    expect(link).toHaveAttribute('href', 'https://artifact-preview.invalid/runbook');
    expect(link).toHaveAttribute('target', '_blank');
    expect(link).toHaveAttribute('rel', 'noopener noreferrer');
    await user.click(p.getByRole('button', { name: 'Odd · Link' }));
    expect(p.getByText('javascript:alert(1)').tagName).toBe('PRE');
  });

  it('rejects oversized uploads and a missing body before calling the Board', async () => {
    const user = userEvent.setup();
    const fake = fakeArtifactBoard();
    renderScreen(fake);
    const p = await panel();
    await p.findByText('No artifacts yet.');
    await user.click(p.getByRole('button', { name: 'Add artifact' }));
    await user.click(p.getByRole('button', { name: 'Create artifact' }));
    expect(await p.findByText('Enter a name')).toBeInTheDocument();
    expect(p.getByText('Enter the content')).toBeInTheDocument();
    await user.type(p.getByLabelText('Name'), 'Big');
    await user.upload(
      p.getByLabelText('Attach images or videos'),
      new File([new Uint8Array(300 * 1024)], 'big.png', { type: 'image/png' }),
    );
    await user.click(p.getByRole('button', { name: 'Create artifact' }));
    expect(await p.findByText('Each file must be 256 KiB or smaller.')).toBeInTheDocument();
    expect(fake.calls.create).not.toHaveBeenCalled();
    await user.click(p.getByRole('button', { name: 'Cancel' }));
    expect(p.queryByLabelText('Name')).not.toBeInTheDocument();
    expect(p.getByRole('button', { name: 'Add artifact' })).toHaveFocus();
  });

  it('only offers uploads for notes and plans', async () => {
    const user = userEvent.setup();
    renderScreen(fakeArtifactBoard());
    const p = await panel();
    await user.click(await p.findByRole('button', { name: 'Add artifact' }));
    expect(p.getByLabelText('Attach images or videos')).toBeInTheDocument();
    await user.selectOptions(p.getByLabelText('Type'), 'HTML');
    expect(p.queryByLabelText('Attach images or videos')).not.toBeInTheDocument();
    await user.selectOptions(p.getByLabelText('Type'), 'Plan');
    expect(p.getByLabelText('Attach images or videos')).toBeInTheDocument();
  });

  it('pages artifacts and versions with the order token', async () => {
    const user = userEvent.setup();
    const fake = fakeArtifactBoard({ pageSize: 2 });
    for (const name of ['A', 'B', 'C']) fake.seed({ kind: Kind.GENERIC, name, body: name });
    renderScreen(fake);
    const p = await panel();
    await p.findByRole('button', { name: 'A · Note' });
    expect(p.queryByRole('button', { name: 'C · Note' })).not.toBeInTheDocument();
    await user.click(p.getByRole('button', { name: 'Load more artifacts' }));
    expect(await p.findByRole('button', { name: 'C · Note' })).toBeInTheDocument();
    expect(fake.calls.list.mock.calls.map(([request]) => [request.afterNumber, request.ifOrder])).toEqual([
      [0n, undefined],
      [2n, expect.stringMatching(/^order-/)],
    ]);
    expect(p.queryByRole('button', { name: 'Load more artifacts' })).not.toBeInTheDocument();
  });

  it('opens the permalinked artifact and version, fetching it when it is not on the first page', async () => {
    const fake = fakeArtifactBoard({ pageSize: 1 });
    const first = fake.seed({ kind: Kind.GENERIC, name: 'First', body: 'one' });
    fake.seed({ kind: Kind.GENERIC, name: 'Second', body: 'two' });
    await fake.client.updateIssueArtifact(
      create(board.UpdateIssueArtifactRequestSchema, {
        boardId: 'brd-1',
        issueId: 'iss-1',
        artifactNumber: 2n,
        name: 'Second',
        body: 'two v2',
      }),
    );
    expect(first).toBe(1n);
    renderScreen(fake, { artifact: '2', version: '1' });
    const p = await panel();
    const second = await p.findByRole('button', { name: 'Second · Note' });
    expect(second).toHaveAttribute('aria-expanded', 'true');
    expect(fake.rpc.getIssueArtifact).toHaveBeenCalledWith(
      expect.objectContaining({ artifactNumber: 2n }),
      expect.anything(),
    );
    expect(await p.findByText(/^Version 1 · ada/)).toBeInTheDocument();
    expect(await p.findByRole('button', { name: 'Restore this version' })).toBeInTheDocument();
    expect(p.getByRole('button', { name: 'First · Note' })).toHaveAttribute('aria-expanded', 'false');
  });

  it('lets the operator pick the issue', async () => {
    const user = userEvent.setup();
    const onIssueChange = vi.fn();
    const fake = fakeArtifactBoard({
      issues: [create(board.IssueSchema, { id: 'iss-2', number: 2n, title: 'Second issue' })],
    });
    renderScreen(fake, { onIssueChange });
    await screen.findByRole('option', { name: '#2 Second issue' });
    await user.selectOptions(screen.getByLabelText('Issue'), '#2 Second issue');
    expect(onIssueChange).toHaveBeenCalledWith('iss-2');
  });

  it('asks for an issue before listing artifacts', async () => {
    const fake = fakeArtifactBoard();
    const queryClient = new QueryClient();
    render(
      <QueryClientProvider client={queryClient}>
        <BoardClientProvider client={fake.client}>
          <ArtifactsScreen boardId="brd-1" onIssueChange={() => undefined} />
        </BoardClientProvider>
      </QueryClientProvider>,
    );
    expect(await screen.findByText('Select an issue to see its artifacts.')).toBeInTheDocument();
    expect(fake.rpc.listIssueArtifacts).not.toHaveBeenCalled();
  });

  it('reports a failed list', async () => {
    const fake = fakeArtifactBoard();
    fake.rpc.listIssueArtifacts.mockRejectedValueOnce(new Error('boom'));
    renderScreen(fake);
    expect(await screen.findByText('boom')).toBeInTheDocument();
  });
});
