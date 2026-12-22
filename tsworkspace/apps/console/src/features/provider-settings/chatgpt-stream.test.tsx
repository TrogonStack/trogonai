import { act, fireEvent, render, screen } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';

import { withFeatures } from '@/test/dashboard-capabilities';

import { ChatGPTConnection } from './chatgpt-connection';
import { testPlan } from './chatgpt-plan';

const request = {
  slot: 'personal',
  connectionId: 'test-connection',
  prompt: 'say hello',
  model: 'test-model',
} as const;
const active = {
  state: 'active',
  deployment: { organization: 'acme', environment: 'development', displayName: 'Acme Dev' },
  connectionId: request.connectionId,
  models: [request.model],
};
const trace = {
  id: 'd'.repeat(32),
  operation: 'responses',
  via: 'llm-gateway',
  model: request.model,
  startedAt: Date.now(),
  durationMs: 133,
  httpStatus: 200,
};
const answer = {
  model: 'test-revision',
  text: 'Final answer',
  trace: { ...trace, outputKind: 'text', outputTokens: 2 },
};
const encode = (text: string) => new TextEncoder().encode(text);
const event = (kind: string, data: unknown) => 'event: ' + kind + '\ndata: ' + JSON.stringify(data) + '\n\n';
const delta = (text: string) => event('delta', { text });
const completed = event('completed', answer);
const headers = { 'Content-Type': 'text/event-stream; charset=utf-8' };

afterEach(() => {
  vi.unstubAllGlobals();
});

async function start() {
  let source!: ReadableStreamDefaultController<Uint8Array>;
  const cancel = vi.fn();
  const stream = new ReadableStream<Uint8Array>({
    start(controller) {
      source = controller;
    },
    cancel,
  });
  const fetch = vi
    .fn<typeof globalThis.fetch>()
    .mockResolvedValueOnce(Response.json(active))
    .mockResolvedValueOnce(new Response(stream, { headers }));
  vi.stubGlobal('fetch', fetch);
  const view = render(withFeatures(<ChatGPTConnection />, 'request-history'));
  fireEvent.click(await screen.findByRole('button', { name: 'Send test prompt' }));
  const push = async (frame: string) => act(async () => source.enqueue(encode(frame)));
  const close = async () => act(async () => source.close());
  return { fetch, push, close, source, cancel, view };
}

it('shows provisional text as plain text, then replaces it with the final answer only after clean EOF', async () => {
  const { fetch, push, close } = await start();
  expect(fetch.mock.calls[1][0]).toBe('/auth/chatgpt/test');
  expect(fetch.mock.calls[1][1]).toMatchObject({
    credentials: 'same-origin',
    redirect: 'error',
    cache: 'no-store',
    method: 'POST',
    headers: { Accept: 'text/event-stream' },
  });
  await push(delta('<strong>Hello</strong>'));
  expect(screen.getByText('<strong>Hello</strong>')).toBeVisible();
  await push(delta(' 🌍'));
  expect(screen.getByText('<strong>Hello</strong> 🌍')).toBeVisible();
  expect(screen.getByRole('combobox', { name: 'Model' })).toBeDisabled();
  await push(completed);
  expect(screen.queryByText(answer.text)).toBeNull();
  expect(screen.queryByRole('region', { name: 'Request traces' })).toBeNull();
  await close();
  expect(screen.getByText(answer.text)).toBeVisible();
  expect(screen.queryByText(/Hello/)).toBeNull();
  expect(await screen.findByRole('region', { name: 'Request traces' })).toHaveTextContent('2 output tokens');
  expect(screen.getByRole('button', { name: 'Send test prompt' })).toBeEnabled();
  expect(fetch).toHaveBeenCalledTimes(2);
});

it('shows a terminal quota failure and discards provisional text without replaying the prompt', async () => {
  const { fetch, push, close } = await start();
  await push(delta('Provisional'));
  expect(screen.getByText('Provisional')).toBeVisible();
  await push(event('error', { error: 'quota', trace: { ...trace, error: 'quota' } }));
  await close();
  expect(screen.queryByText('Provisional')).toBeNull();
  expect(screen.getByRole('alert')).toHaveTextContent(/quota/i);
  expect(await screen.findByRole('region', { name: 'Request traces' })).toHaveTextContent('HTTP 200');
  expect(fetch).toHaveBeenCalledTimes(2);
});

it.each(['truncated', 'transfer failed', 'access changed'])('clears provisional output when %s', async (failure) => {
  const { fetch, push, close, source } = await start();
  await push(delta('Provisional'));
  expect(screen.getByText('Provisional')).toBeVisible();
  if (failure === 'transfer failed') {
    await push(completed);
    await act(async () => source.error(new Error('private diagnostic')));
  } else {
    if (failure === 'access changed') await push(event('error', { error: 'reconnect' }));
    await close();
  }
  expect(screen.getByRole('alert')).toHaveTextContent(failure === 'access changed' ? /access changed/i : /may count/i);
  expect(screen.queryByText(/Provisional|private diagnostic|Final answer/)).toBeNull();
  expect(screen.queryByRole('region', { name: 'Request traces' })).toBeNull();
  expect(fetch).toHaveBeenCalledTimes(2);
});

it.each(['stop', 'unmount'])('aborts the reader and discards provisional output on %s', async (operation) => {
  const { fetch, push, cancel, view } = await start();
  await push(delta('Provisional'));
  expect(screen.getByText('Provisional')).toBeVisible();
  if (operation === 'stop') {
    fireEvent.click(screen.getByRole('button', { name: 'Stop' }));
    expect(screen.getByRole('button', { name: 'Send test prompt' })).toBeEnabled();
    expect(screen.getByText(/stopped.*may count/i)).toBeVisible();
  } else view.unmount();
  expect(fetch.mock.calls[1][1]?.signal?.aborted).toBe(true);
  expect(cancel).toHaveBeenCalledOnce();
  expect(screen.queryByText('Provisional')).toBeNull();
  expect(fetch).toHaveBeenCalledTimes(2);
});

it('ignores a late reply after stopping before the stream opens and sending another prompt', async () => {
  let resolve!: (response: Response) => void;
  const first = new Promise<Response>((done) => {
    resolve = done;
  });
  const fetch = vi
    .fn<typeof globalThis.fetch>()
    .mockResolvedValueOnce(Response.json(active))
    .mockReturnValueOnce(first)
    .mockResolvedValueOnce(new Response(completed, { headers }));
  vi.stubGlobal('fetch', fetch);
  render(withFeatures(<ChatGPTConnection />, 'request-history'));
  fireEvent.click(await screen.findByRole('button', { name: 'Send test prompt' }));
  fireEvent.click(screen.getByRole('button', { name: 'Stop' }));
  fireEvent.click(screen.getByRole('button', { name: 'Send test prompt' }));
  expect(await screen.findByText(answer.text)).toBeVisible();
  const old = new Response(delta('Old reply') + event('error', { error: 'reconnect' }), { headers });
  await act(async () => resolve(old));
  expect(old.bodyUsed).toBe(true);
  expect(screen.getByText(answer.text)).toBeVisible();
  expect(screen.queryByText('Old reply')).toBeNull();
  expect(screen.queryByRole('alert')).toBeNull();
  expect(fetch).toHaveBeenCalledTimes(3);
});

function read(chunks: Uint8Array[], onDelta = vi.fn()) {
  const stream = new ReadableStream<Uint8Array>({
    start(controller) {
      for (const chunk of chunks) controller.enqueue(chunk);
      controller.close();
    },
  });
  vi.stubGlobal('fetch', vi.fn<typeof fetch>().mockResolvedValueOnce(new Response(stream, { headers })));
  return testPlan(request, new AbortController().signal, onDelta);
}

it('handles UTF-8, JSON and CRLF split across arbitrary transport chunks', async () => {
  const bytes = encode((delta('🌏') + delta('\nline') + completed).replaceAll('\n', '\r\n'));
  const onDelta = vi.fn();
  await expect(
    read(
      Array.from(bytes, (byte) => Uint8Array.of(byte)),
      onDelta,
    ),
  ).resolves.toEqual(answer);
  expect(onDelta.mock.calls).toEqual([['🌏'], ['\nline']]);
});

it('accepts an authoritative tool-only completion with no preview', async () => {
  const tool = { model: request.model, text: null, trace: { ...trace, outputKind: 'non_text' } };
  await expect(read([encode(event('completed', tool))])).resolves.toEqual(tool);
});

it.each(
  [
    ['', 'missing terminal'],
    [completed.trimEnd(), 'unfinished terminal'],
    [completed + completed, 'duplicate terminal'],
    [completed + delta('private'), 'trailing content'],
    [event('delta', { text: 'private', arguments: 'private' }) + completed, 'tool arguments'],
    [event('error', { error: 'usage-limit', detail: 'private' }), 'unrecognized diagnostic'],
    [event('completed', { error: 'quota' }), 'error as success'],
    [
      event('completed', { model: request.model, text: 'private', trace: { ...trace, outputKind: 'empty' } }),
      'inconsistent output',
    ],
    [event('response.output_text.delta', { text: 'private' }) + completed, 'unfiltered provider frame'],
    ['event: delta\ndata: private\n\n' + completed, 'malformed JSON'],
  ].map(([body, label]) => ({ body, label })),
)('rejects $label', async ({ body }) => {
  const onDelta = vi.fn();
  await expect(read([encode(body)], onDelta)).resolves.toMatchObject({ error: 'incomplete' });
  expect(onDelta).not.toHaveBeenCalled();
});

it('rejects invalid UTF-8 and oversized responses before displaying text', async () => {
  const onDelta = vi.fn();
  await expect(read([Uint8Array.of(0xff), encode(completed)], onDelta)).resolves.toMatchObject({ error: 'incomplete' });
  await expect(read([encode(delta('x'.repeat(9 * 1024 * 1024))), encode(completed)], onDelta)).resolves.toMatchObject({
    error: 'incomplete',
    reason: 'too-large',
  });
  expect(onDelta).not.toHaveBeenCalled();
});
