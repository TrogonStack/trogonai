import { create } from '@bufbuild/protobuf';
import { act, fireEvent, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { board } from '@trogonai/proto';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { createBoardRest, type BoardRest } from '../rest';
import { attachmentLimit } from './attachments';
import { resetPageLifecycle } from './page-lifecycle';
import { fakeClient, fakeRest, json, message, renderInspector, thread } from './test-support';

const open = { channel: 'general', thread: 't-1' };
const file = (name: string, type: string, body: BlobPart = 'bytes') => new File([body], name, { type });

// Hands out a fresh attachment ID per upload and answers downloads with the given bodies.
function attachmentRest(downloads: Record<string, { body: string; type: string }> = {}) {
  let next = 0;
  return fakeRest(async (path) => {
    if (path === '/board/v1alpha1/boards/brd-1/attachments') return json({ attachment: { id: `att-${++next}` } }, 201);
    const id = decodeURIComponent(path.split('/').pop()!);
    if (path.startsWith('/board/v1alpha1/boards/brd-1/attachments/') && downloads[id]) {
      return new Response(downloads[id].body, { headers: { 'Content-Type': downloads[id].type } });
    }
    if (path.endsWith('/external')) return json({ threadId: 't-1', origin: null, messages: [] });
    throw new Error('Board request failed (404).');
  });
}

const uploads = (rest: ReturnType<typeof fakeRest>) =>
  rest.mock.calls.filter(([path]) => path === '/board/v1alpha1/boards/brd-1/attachments');

let created: Blob[];

beforeEach(() => {
  localStorage.clear();
  resetPageLifecycle();
  created = [];
  let count = 0;
  URL.createObjectURL = vi.fn((blob: Blob) => {
    created.push(blob);
    return `blob:test/${++count}`;
  });
  URL.revokeObjectURL = vi.fn();
});

afterEach(() => vi.restoreAllMocks());

describe('composer attachments', () => {
  it('uploads picked files once and reuses their IDs when a lost write is retried', async () => {
    const rest = attachmentRest();
    const writeMessage = vi
      .fn()
      .mockRejectedValueOnce(new Error('Fixture lost the write receipt.'))
      .mockResolvedValue(create(board.WriteResponseSchema, { threadId: 't-new', messageId: 'm-new' }));
    renderInspector(fakeClient({ writeMessage }), { channel: 'random' }, rest);
    const form = await screen.findByRole('form', { name: 'New message' });
    await userEvent.type(within(form).getByLabelText('Message'), 'Release evidence');
    await userEvent.upload(within(form).getByLabelText('Attach files'), [
      file('evidence.png', 'image/png'),
      file('evidence.webm', 'video/webm'),
      file('release.txt', 'text/plain'),
      file('notes', ''),
    ]);
    const pending = within(form).getByRole('list', { name: 'Files to attach' });
    expect(within(pending).getByText('release.txt')).toBeInTheDocument();

    await userEvent.click(within(form).getByRole('button', { name: 'Post message' }));
    expect(await within(form).findByText('Fixture lost the write receipt.')).toBeInTheDocument();
    expect(within(form).getByText('release.txt')).toBeInTheDocument();
    expect(uploads(rest)).toHaveLength(4);
    const [path, init] = uploads(rest)[0]!;
    expect(path).toBe('/board/v1alpha1/boards/brd-1/attachments');
    expect(init?.headers).toEqual({ 'Content-Type': 'image/png', 'X-Board-Filename': 'evidence.png' });
    expect(init?.body).toBeInstanceOf(File);
    expect(uploads(rest)[3]![1]?.headers).toMatchObject({ 'Content-Type': 'application/octet-stream' });

    await userEvent.click(within(form).getByRole('button', { name: 'Post message' }));
    await waitFor(() => expect(writeMessage).toHaveBeenCalledTimes(2));
    expect(uploads(rest)).toHaveLength(4);
    const [first, second] = writeMessage.mock.calls.map(([request]) => request as board.WriteMessageRequest);
    expect(second!.idempotencyKey).toBe(first!.idempotencyKey);
    expect(second!.action.value).toMatchObject({
      channel: 'random',
      content: { markdown: 'Release evidence', attachmentIds: ['att-1', 'att-2', 'att-3', 'att-4'] },
    });
    await waitFor(() => expect(within(form).queryByRole('list', { name: 'Files to attach' })).toBeNull());
  });

  it('encodes the file name and attaches files to a new task', async () => {
    const rest = attachmentRest();
    const changeTask = vi.fn(async (..._args: any[]) => create(board.WriteResponseSchema, { threadId: 't-task' }));
    renderInspector(fakeClient({ changeTask }), { channel: 'general' }, rest);
    const form = await screen.findByRole('form', { name: 'New message' });
    await userEvent.click(within(form).getByLabelText('Create as task'));
    await userEvent.upload(within(form).getByLabelText('Attach files'), file('plan ü.md', 'text/markdown'));
    await userEvent.click(within(form).getByRole('button', { name: 'Create task' }));
    await waitFor(() => expect(changeTask).toHaveBeenCalledTimes(1));
    expect(uploads(rest)[0]![1]?.headers).toMatchObject({ 'X-Board-Filename': 'plan%20%C3%BC.md' });
    expect(changeTask.mock.calls[0]![0]).toMatchObject({
      action: { case: 'create', value: { post: { content: { markdown: '', attachmentIds: ['att-1'] } } } },
    });
  });

  it('refuses empty, oversized and extra files, and removes a file on request', async () => {
    const rest = attachmentRest();
    renderInspector(fakeClient(), { channel: 'general' }, rest);
    const form = await screen.findByRole('form', { name: 'New message' });
    const picker = within(form).getByLabelText('Attach files');
    await userEvent.upload(picker, file('empty.txt', 'text/plain', ''));
    expect(await screen.findByText('empty.txt must be between 1 byte and 4 MB.')).toBeInTheDocument();
    await userEvent.upload(picker, file('huge.bin', '', new Uint8Array(attachmentLimit + 1)));
    expect(await screen.findByText('huge.bin must be between 1 byte and 4 MB.')).toBeInTheDocument();
    await userEvent.upload(
      picker,
      Array.from({ length: 11 }, (_, index) => file(`f${index}.txt`, 'text/plain')),
    );
    expect(await screen.findByText('A message can include up to 10 attachments.')).toBeInTheDocument();
    const pending = within(form).getByRole('list', { name: 'Files to attach' });
    expect(within(pending).getAllByRole('listitem')).toHaveLength(10);
    expect(within(pending).queryByText('f10.txt')).toBeNull();
    await userEvent.click(within(pending).getByRole('button', { name: 'Remove f3.txt' }));
    expect(within(pending).queryByText('f3.txt')).toBeNull();
    expect(within(pending).getAllByRole('listitem')).toHaveLength(9);
    expect(uploads(rest)).toHaveLength(0);
  });

  it('attaches pasted files to a reply and sends a files-only reply', async () => {
    const rest = attachmentRest();
    const writeMessage = vi.fn(async (..._args: any[]) => create(board.WriteResponseSchema, { threadId: 't-1' }));
    renderInspector(fakeClient({ writeMessage }), open, rest);
    const form = await screen.findByRole('form', { name: 'Reply' });
    fireEvent.paste(within(form).getByLabelText('Reply'), {
      clipboardData: { files: [file('pasted.txt', 'text/plain', 'pasted footage notes')] },
    });
    expect(await within(form).findByText('pasted.txt')).toBeInTheDocument();
    await userEvent.click(within(form).getByRole('button', { name: 'Send reply' }));
    await waitFor(() => expect(writeMessage).toHaveBeenCalledTimes(1));
    expect(writeMessage.mock.calls[0]![0]).toMatchObject({
      action: { case: 'reply', value: { content: { markdown: '', attachmentIds: ['att-1'] } } },
    });
  });

  it('attaches files to a scheduled reply', async () => {
    const rest = attachmentRest();
    const createSchedule = vi.fn(async (..._args: any[]) => create(board.ScheduleSchema, { id: 's-1' }));
    renderInspector(fakeClient({ createSchedule }), open, rest);
    const form = await screen.findByRole('form', { name: 'Reply' });
    await userEvent.upload(within(form).getByLabelText('Attach files'), file('later.txt', 'text/plain'));
    await userEvent.selectOptions(within(form).getByLabelText('Reply delivery'), 'once');
    const at = new Date(Date.now() + 3_600_000);
    const local = new Date(at.getTime() - at.getTimezoneOffset() * 60_000).toISOString().slice(0, 16);
    await userEvent.type(within(form).getByLabelText('Send at'), local);
    await userEvent.click(within(form).getByRole('button', { name: 'Schedule reply' }));
    await waitFor(() => expect(createSchedule).toHaveBeenCalledTimes(1));
    expect(createSchedule.mock.calls[0]![0]).toMatchObject({
      spec: { target: { case: 'threadId', value: 't-1' }, content: { attachmentIds: ['att-1'] } },
    });
  });

  it('rechecks the send time after uploading files', async () => {
    const now = Date.now.bind(Date);
    const rest = fakeRest(async (path) => {
      if (path.endsWith('/attachments')) {
        vi.spyOn(Date, 'now').mockImplementation(() => now() + 7_200_000);
        return json({ attachment: { id: 'att-1' } }, 201);
      }
      throw new Error('Unavailable');
    });
    const createSchedule = vi.fn().mockResolvedValue({});
    renderInspector(fakeClient({ createSchedule }), { channel: 'general' }, rest);
    const form = within(await screen.findByRole('form', { name: 'New message' }));
    await userEvent.upload(form.getByLabelText('Attach files'), file('later.txt', 'text/plain'));
    await userEvent.selectOptions(form.getByLabelText('Post delivery'), 'once');
    const at = new Date(Date.now() + 3_600_000);
    const local = new Date(at.getTime() - at.getTimezoneOffset() * 60_000).toISOString().slice(0, 16);
    await userEvent.type(form.getByLabelText('Send at'), local);
    await userEvent.click(form.getByRole('button', { name: 'Schedule message' }));
    expect(await form.findByRole('alert')).toHaveTextContent('Choose a future send time.');
    expect(createSchedule).not.toHaveBeenCalled();
    expect(uploads(rest)).toHaveLength(1);
  });

  it('retries a scheduled reply whose time passed with the files it already uploaded', async () => {
    const rest = attachmentRest();
    const createSchedule = vi
      .fn()
      .mockRejectedValueOnce(new Error('No acknowledgement'))
      .mockResolvedValue(create(board.ScheduleSchema, {}));
    const getSchedule = vi.fn(async () => {
      const { scheduleId, spec } = createSchedule.mock.calls[0]![0] as board.CreateScheduleRequest;
      return create(board.ScheduleSchema, {
        id: scheduleId,
        spec: {
          firstAtMs: spec!.firstAtMs,
          target: spec!.target,
          content: { attachments: [{ id: 'att-1', name: 'later.txt' }] },
        },
        state: board.Schedule_State.DELIVERING,
      });
    });
    renderInspector(fakeClient({ createSchedule, getSchedule }), open, rest);
    const form = await screen.findByRole('form', { name: 'Reply' });
    await userEvent.upload(within(form).getByLabelText('Attach files'), file('later.txt', 'text/plain'));
    await userEvent.selectOptions(within(form).getByLabelText('Reply delivery'), 'once');
    const at = new Date(Date.now() + 3_600_000);
    const local = new Date(at.getTime() - at.getTimezoneOffset() * 60_000).toISOString().slice(0, 16);
    await userEvent.type(within(form).getByLabelText('Send at'), local);
    await userEvent.click(within(form).getByRole('button', { name: 'Schedule reply' }));
    expect(await within(form).findByRole('alert')).toHaveTextContent('No acknowledgement');
    expect(uploads(rest)).toHaveLength(1);
    const now = Date.now.bind(Date);
    const clock = vi.spyOn(Date, 'now').mockImplementation(() => now() + 7_200_000);
    try {
      await userEvent.click(within(form).getByRole('button', { name: 'Schedule reply' }));
      expect(await screen.findByText('Reply scheduled.')).toBeInTheDocument();
    } finally {
      clock.mockRestore();
    }
    expect(uploads(rest)).toHaveLength(1);
    expect(createSchedule).toHaveBeenCalledTimes(1);
    const first = createSchedule.mock.calls[0]![0] as board.CreateScheduleRequest;
    expect(getSchedule).toHaveBeenCalledWith({ boardId: first.boardId, scheduleId: first.scheduleId });
    expect(first.spec?.content?.attachmentIds).toEqual(['att-1']);
  });
});

describe('message attachments', () => {
  const attachments = [
    { id: 'att-png', name: 'evidence.png', mediaType: 'image/png', size: 4n },
    { id: 'att-webm', name: 'evidence.webm', mediaType: 'video/webm', size: 4n },
    { id: 'att-gif', name: 'spoofed.gif', mediaType: 'image/gif', size: 4n },
    { id: 'att-html', name: 'unsafe.html', mediaType: 'text/html', size: 4n },
    { id: 'att-txt', name: 'release.txt', mediaType: 'text/plain', size: 14n },
  ];
  const withFiles = () =>
    fakeClient({
      getThread: vi.fn(async (..._args: any[]) =>
        thread('t-1', [
          message('m-1', 'Release evidence', {
            content: { markdown: 'Release evidence', attachments } as board.Message['content'],
          }),
        ]),
      ),
    });
  const downloads = {
    'att-png': { body: 'png', type: 'image/png' },
    'att-webm': { body: 'webm', type: 'video/webm' },
    'att-gif': { body: '<p>', type: 'text/html' },
    'att-html': { body: '<p>', type: 'text/html' },
    'att-txt': { body: 'green release\n', type: 'text/plain' },
  };

  it('previews only images and video whose served type matches, and offers every file for download', async () => {
    const rest = attachmentRest(downloads);
    renderInspector(withFiles(), open, rest);
    const article = await screen.findByRole('article', { name: 'Message from alice' });
    const image = await within(article).findByRole('img', { name: 'evidence.png' });
    expect(image.getAttribute('src')).toMatch(/^blob:/);
    const video = article.querySelector('video')!;
    await waitFor(() => expect(video.getAttribute('src')).toMatch(/^blob:/));
    expect(video).toHaveAttribute('controls');
    expect(video).toHaveAttribute('preload', 'metadata');
    expect(video).toHaveAttribute('aria-label', 'evidence.webm');
    await waitFor(() =>
      expect(rest.mock.calls.some(([path]) => path === '/board/v1alpha1/boards/brd-1/attachments/att-gif')).toBe(true),
    );
    expect(article.querySelectorAll('img, video, iframe, object, embed')).toHaveLength(2);
    for (const file of attachments) {
      expect(within(article).getByRole('button', { name: `Download ${file.name}` })).toHaveTextContent(file.name);
    }
    expect(rest.mock.calls.some(([path]) => path.endsWith('/att-html'))).toBe(false);
  });

  it('downloads a file through the Console with its name', async () => {
    const rest = attachmentRest(downloads);
    const clicked: HTMLAnchorElement[] = [];
    vi.spyOn(HTMLAnchorElement.prototype, 'click').mockImplementation(function (this: HTMLAnchorElement) {
      clicked.push(this);
    });
    renderInspector(withFiles(), open, rest);
    const article = await screen.findByRole('article', { name: 'Message from alice' });
    await userEvent.click(within(article).getByRole('button', { name: 'Download release.txt' }));
    await waitFor(() => expect(clicked).toHaveLength(1));
    expect(clicked[0]!.download).toBe('release.txt');
    expect(clicked[0]!.getAttribute('href')).toMatch(/^blob:/);
    expect(await created.at(-1)!.text()).toBe('green release\n');
    const call = rest.mock.calls.find(([path]) => path === '/board/v1alpha1/boards/brd-1/attachments/att-txt');
    expect(call?.[1]?.body).toBeUndefined();
  });

  it('reports a failed download', async () => {
    const rest: BoardRest = fakeRest(async (path) => {
      if (path.endsWith('/att-txt')) throw new Error('attachment not found');
      return json({ threadId: 't-1', origin: null, messages: [] });
    });
    renderInspector(withFiles(), open, rest);
    const article = await screen.findByRole('article', { name: 'Message from alice' });
    await userEvent.click(within(article).getByRole('button', { name: 'Download release.txt' }));
    expect(await screen.findByText('attachment not found')).toBeInTheDocument();
  });

  // Answers attachment calls the way the Console server does, so the page's own REST client reads the refusal.
  const consoleServer = (attachment: (id: keyof typeof downloads) => Response) =>
    vi.spyOn(globalThis, 'fetch').mockImplementation(async (input) => {
      const path = String(input);
      return path.includes('/attachments/')
        ? attachment(path.split('/').pop() as keyof typeof downloads)
        : json({ threadId: 't-1', origin: null, messages: [] });
    });
  const served = (id: keyof typeof downloads) =>
    new Response(downloads[id].body, { headers: { 'Content-Type': downloads[id].type } });

  it('previews and downloads nothing for a signed-out reader and asks to sign in', async () => {
    const fetched = consoleServer(
      () =>
        new Response(JSON.stringify({ code: 'unauthenticated', message: 'Sign in to use Board.' }), {
          status: 401,
          headers: { 'Content-Type': 'application/json', 'TrogonAI-Board-State': 'sign-in-required' },
        }),
    );
    const onCredentialRefused = vi.fn();
    const clicked = vi.spyOn(HTMLAnchorElement.prototype, 'click').mockImplementation(() => undefined);
    renderInspector(withFiles(), open, createBoardRest({ onCredentialRefused }));
    const article = await screen.findByRole('article', { name: 'Message from alice' });
    // The three previewable files are each refused before the download is tried.
    await waitFor(() => expect(onCredentialRefused).toHaveBeenCalledTimes(3));
    await userEvent.click(within(article).getByRole('button', { name: 'Download evidence.png' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('Sign in to use Board.');
    expect(onCredentialRefused).toHaveBeenCalledTimes(4);
    expect(fetched.mock.calls.filter(([path]) => String(path).endsWith('/att-png'))).toHaveLength(2);
    expect(article.querySelectorAll('img, video')).toHaveLength(0);
    expect(created).toHaveLength(0);
    expect(clicked).not.toHaveBeenCalled();
  });

  it('asks Board again for every preview and download so revoked access shows a denial', async () => {
    let revoked = false;
    const fetched = consoleServer((id) =>
      revoked ? json({ code: 'not_found', message: 'attachment not found' }, 404) : served(id),
    );
    const clicked = vi.spyOn(HTMLAnchorElement.prototype, 'click').mockImplementation(() => undefined);
    renderInspector(withFiles(), open, createBoardRest());
    const article = await screen.findByRole('article', { name: 'Message from alice' });
    await waitFor(() => expect(article.querySelectorAll('img, video')).toHaveLength(2));
    await userEvent.click(within(article).getByRole('button', { name: 'Download evidence.png' }));
    await waitFor(() => expect(clicked).toHaveBeenCalledTimes(1));
    expect(created).toHaveLength(3);

    revoked = true;
    await userEvent.click(within(article).getByRole('button', { name: 'Download evidence.png' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('attachment not found');
    expect(clicked).toHaveBeenCalledTimes(1);

    // A page restored from the back/forward cache loads its previews again with the access held now.
    const before = fetched.mock.calls.length;
    act(() => void window.dispatchEvent(new Event('pagehide')));
    act(() => void window.dispatchEvent(new PageTransitionEvent('pageshow', { persisted: true })));
    await waitFor(() => expect(fetched.mock.calls.length).toBe(before + 3));
    await act(async () => undefined);
    expect(article.querySelectorAll('img, video')).toHaveLength(0);
    expect(created).toHaveLength(3);
  });

  it('lists attachment names on a scheduled message', async () => {
    const listSchedules = vi.fn(async (..._args: any[]) =>
      create(board.ListSchedulesResponseSchema, {
        schedules: [
          create(board.ScheduleSchema, {
            id: 's-1',
            state: board.Schedule_State.PENDING,
            spec: {
              target: { case: 'channel', value: 'general' },
              content: { markdown: 'Later', attachments: [{ id: 'att-1', name: 'later.txt' }] },
            },
          }),
        ],
      }),
    );
    renderInspector(fakeClient({ listSchedules }), { channel: 'general' });
    const panel = await screen.findByRole('region', { name: 'Scheduled messages' });
    const list = await within(panel).findByRole('list', { name: 'Attachments' });
    expect(within(list).getByText('later.txt')).toBeInTheDocument();
  });
});

describe('Board REST client', () => {
  it('posts same-origin with the session tag and reports Board errors', async () => {
    const { createBoardRest, boardRestPath } = await import('../rest');
    const fetchMock = vi
      .spyOn(globalThis, 'fetch')
      .mockResolvedValueOnce(new Response('ok'))
      .mockResolvedValueOnce(json({ code: 'too_large', message: 'attachments are at most 4 MB' }, 413))
      .mockResolvedValueOnce(new Response('', { status: 409, headers: { 'TrogonAI-Session': 'mismatch' } }))
      .mockResolvedValueOnce(new Response('nope', { status: 500 }));
    const onCredentialRefused = vi.fn();
    const rest = createBoardRest({ sessionTag: 'tag-1', onCredentialRefused });
    const path = boardRestPath('brd 1', 'attachments', 'a/b');
    expect(path).toBe('/board/v1alpha1/boards/brd%201/attachments/a%2Fb');
    await rest(path);
    const [url, init] = fetchMock.mock.calls[0]!;
    expect(url).toBe(path);
    expect(init).toMatchObject({
      method: 'POST',
      credentials: 'same-origin',
      mode: 'same-origin',
      redirect: 'error',
      cache: 'no-store',
    });
    expect(new Headers(init!.headers).get('TrogonAI-Session')).toBe('tag-1');
    expect(new Headers(init!.headers).get('Authorization')).toBeNull();
    await expect(rest(path)).rejects.toThrow('attachments are at most 4 MB');
    expect(onCredentialRefused).not.toHaveBeenCalled();
    await expect(rest(path)).rejects.toThrow('Session changed');
    expect(onCredentialRefused).toHaveBeenCalledTimes(1);
    await expect(rest(path)).rejects.toThrow('Board request failed (500).');
  });
});
