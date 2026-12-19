import { expect, it, vi } from 'vitest';

import { planModels, PlanRequestError, planTurn } from './plan-responses';

let send: () => Promise<Response>;
const signal = new AbortController().signal;
const turn = () => planTurn(send, 'requested', signal);
const headers = { 'Content-Type': 'text/event-stream; charset=utf-8' };
const answer = {
  id: 'response',
  status: 'completed',
  model: 'served',
  output: [
    { type: 'reasoning', summary: [] },
    {
      type: 'message',
      role: 'assistant',
      status: 'completed',
      content: [
        { type: 'output_text', text: 'Hi ' },
        { type: 'output_text', text: '🌎' },
      ],
    },
  ],
};

function frame(type: string, response?: unknown) {
  return 'event: ' + type + '\ndata: ' + JSON.stringify({ type, response }) + '\n\n';
}

function serve(response: Response) {
  const request = vi.fn<() => Promise<Response>>().mockResolvedValueOnce(response);
  send = request;
  return request;
}

it('lists only model IDs from the selected account', async () => {
  const request = serve(Response.json({ data: [{ id: 'alpha', owned_by: 'other' }, { id: 'beta' }, { id: 'alpha' }] }));
  expect(await planModels(send)).toEqual(['alpha', 'beta']);
  expect(request).toHaveBeenCalledOnce();
});

it('returns the authoritative model and text without waiting for EOF', async () => {
  const cancelled = vi.fn();
  const source = [
    ': ping\n\n',
    frame('response.created', { id: answer.id }),
    'data: {"type":"response.output_text.delta","delta":"partial"}\n\n',
    frame('response.completed', answer).replace(',"response"', ',\ndata: "response"'),
  ]
    .join('')
    .replaceAll('\n', '\r\n');
  const stream = new ReadableStream<Uint8Array>({
    start(controller) {
      for (const byte of new TextEncoder().encode(source)) controller.enqueue(Uint8Array.of(byte));
    },
    cancel: cancelled,
  });
  const request = serve(new Response(stream, { headers }));
  expect(await turn()).toEqual({ model: 'served', text: 'Hi 🌎' });
  expect(cancelled).toHaveBeenCalledOnce();
  expect(request).toHaveBeenCalledOnce();
});

it('waits for the LLM Gateway to confirm the transfer before reporting a completed stream', async () => {
  const stream = new ReadableStream<Uint8Array>({
    start(controller) {
      controller.enqueue(new TextEncoder().encode(frame('response.completed', answer)));
      setTimeout(() => controller.error(new Error('interrupted')), 10);
    },
  });
  const sent = serve(new Response(stream, { headers: { ...headers, 'x-trogonai-upstream': '1' } }));
  await expect(turn()).rejects.toMatchObject({ kind: 'incomplete', reason: 'truncated', httpStatus: 200 });
  expect(sent).toHaveBeenCalledOnce();
});

it.each([
  [401, 'auth-unavailable'],
  [403, 'rejected'],
  [400, 'rejected'],
  [429, 'rate-limit'],
  [503, 'unavailable'],
] as const)('maps HTTP %s without leaking upstream content or retrying', async (status, kind) => {
  for (const operation of [turn, () => planModels(send)]) {
    const request = serve(new Response('private provider diagnostics', { status }));
    await expect(operation()).rejects.toMatchObject({ kind, message: kind, httpStatus: status });
    expect(request).toHaveBeenCalledOnce();
  }
});

it('hides transport errors and does not retry a prompt whose outcome is unknown', async () => {
  const request = vi.fn().mockRejectedValueOnce(new Error('private transport failure'));
  send = request;
  await expect(turn()).rejects.toEqual(new PlanRequestError('unavailable'));
  expect(request).toHaveBeenCalledOnce();
});

it.each([
  ['partial output', frame('response.output_text.done')],
  ['unterminated completion', frame('response.completed', answer).trimEnd()],
  ['missing terminal event', 'data: [DONE]\n\n'],
  ['malformed JSON', 'data: {\n\n'],
  [
    'conflicting SSE name',
    frame('response.completed', answer).replace('event: response.completed', 'event: response.failed'),
  ],
  ['wrong response', frame('response.created', { id: 'different' }) + frame('response.completed', answer)],
  ['upstream failure', frame('response.failed') + frame('response.completed', answer)],
  ['error event', frame('error') + frame('response.completed', answer)],
  ['premature termination', frame('response.incomplete') + frame('response.completed', answer)],
  ['incomplete status', frame('response.completed', { ...answer, status: 'incomplete' })],
  ['invalid model', frame('response.completed', { ...answer, model: 'bad model' })],
  [
    'missing text field',
    frame('response.completed', {
      output: [{ type: 'message', role: 'assistant', content: [{ type: 'output_text' }] }],
    }),
  ],
  ['incomplete message', frame('response.completed', { output: [{ ...answer.output[1], status: 'incomplete' }] })],
  ['mixed failure', frame('response.completed', { ...answer, error: { message: 'private diagnostic' } })],
  ['missing completion fields', frame('response.completed', {})],
  ['failed tool', frame('response.completed', { output: [{ type: 'function_call', status: 'failed' }] })],
  ['wrong role', frame('response.completed', { ...answer, output: [{ ...answer.output[1], role: 'user' }] })],
])('rejects %s', async (_, sse) => {
  serve(new Response(sse, { headers }));
  await expect(turn()).rejects.toMatchObject({ kind: 'incomplete' });
});

it('rejects malformed and oversized catalogs, unexpected media types and oversized streams', async () => {
  serve(Response.json({ data: [{ id: 'invalid\nmodel' }] }));
  await expect(planModels(send)).rejects.toMatchObject({ kind: 'invalid' });
  serve(Response.json({ data: [{ id: 'model' }], extra: ' '.repeat(8 * 1024 * 1024) }));
  await expect(planModels(send)).rejects.toMatchObject({ kind: 'invalid' });
  serve(new Response(frame('response.completed', answer), { headers: { 'content-type': 'text/html' } }));
  await expect(turn()).rejects.toMatchObject({ kind: 'incomplete' });
  serve(new Response(':' + ' '.repeat(4 * 1024 * 1024) + '\n\n' + frame('response.completed', answer), { headers }));
  await expect(turn()).rejects.toMatchObject({ kind: 'incomplete' });
});

it('lists ChatGPT plan slugs once, skipping hidden entries and ignoring model instructions', async () => {
  serve(
    Response.json({
      models: [
        { slug: 'primary', display_name: 'Primary', visibility: 'list', base_instructions: 'x'.repeat(1024 * 1024) },
        { slug: 'hidden', visibility: 'hide' },
        { slug: 'internal', visibility: 'internal' },
        { slug: 'secondary' },
        { slug: 'primary', visibility: 'list' },
      ],
    }),
  );
  expect(await planModels(send)).toEqual(['primary', 'secondary']);
});

function outputEvent(type: string, fields: Record<string, unknown>) {
  return 'data: ' + JSON.stringify({ type, ...fields }) + '\n\n';
}
const terminal = frame('response.completed', { id: answer.id, output: [], usage: { output_tokens: 1 } });
const textDone = outputEvent('response.output_text.done', { output_index: 1, content_index: 0, text: 'ready' });
const itemDone = outputEvent('response.output_item.done', {
  output_index: 1,
  item: { type: 'message', role: 'assistant', status: 'completed', content: [{ type: 'output_text', text: 'ready' }] },
});

it.each([
  ['empty', terminal],
  ['tool', frame('response.completed', { output: [{ type: 'function_call', arguments: 'private' }] })],
  [
    'reasoning',
    outputEvent('response.output_item.done', { item: { type: 'reasoning', summary: ['private'] } }) + terminal,
  ],
  ['future', frame('response.completed', { output: [{ type: 'future_item', content: { data: 'private' } }] })],
])('keeps %s completions separate from text and failures', async (_, source) => {
  const sent = serve(new Response(source, { headers }));
  expect(await turn()).toEqual({ model: 'requested', modelSource: 'requested', text: null });
  expect(sent).toHaveBeenCalledOnce();
});

it.each([
  ['done text', textDone],
  ['done item', itemDone],
  ['text and item', textDone + itemDone],
  [
    'deltas',
    outputEvent('response.output_text.delta', { delta: 'rea' }) +
      outputEvent('response.output_text.delta', { delta: 'dy' }),
  ],
])('reads %s exactly once when plan completion has only usage and ID', async (_, events) => {
  serve(new Response(events + terminal, { headers }));
  expect(await turn()).toEqual({ model: 'requested', modelSource: 'requested', text: 'ready' });
});

it('keeps the provider model and ordered parts when only response.created includes a model', async () => {
  const created = frame('response.created', { id: answer.id, model: 'served' });
  const extra = outputEvent('response.output_text.done', { output_index: 1, content_index: 1, text: '!' });
  serve(
    new Response(created + extra + textDone + frame('response.completed', { id: answer.id, status: 'completed' }), {
      headers,
    }),
  );
  expect(await turn()).toEqual({ model: 'served', text: 'ready!' });
});

it('accepts finalized message output when the terminal event omits redundant metadata', async () => {
  serve(new Response(frame('response.completed', { id: answer.id, output: answer.output }), { headers }));
  expect(await turn()).toEqual({ model: 'requested', modelSource: 'requested', text: 'Hi 🌎' });
});

it.each([
  ['truncated', textDone + itemDone],
  ['mismatch', frame('response.created', { id: 'different' }) + itemDone + terminal],
  ['provider', textDone + frame('response.failed', { error: { message: 'private diagnostic' } })],
  ['json', 'data: {\n\n'],
] as const)('classifies a %s failure without releasing partial output', async (reason, source) => {
  const sent = serve(new Response(source, { headers }));
  await expect(turn()).rejects.toMatchObject({ kind: 'incomplete', reason, httpStatus: 200 });
  expect(sent).toHaveBeenCalledOnce();
});

it('does not mistake a deadline before the first event for an unsent request', async () => {
  const controller = new AbortController();
  const expired = async (): Promise<Response> => {
    controller.abort(new DOMException('deadline', 'TimeoutError'));
    throw controller.signal.reason;
  };
  await expect(planTurn(expired, 'requested', controller.signal)).rejects.toMatchObject({
    kind: 'incomplete',
    reason: 'timeout',
  });
});

it('keeps a completed part when the assistant item carries only metadata', async () => {
  const metadata = outputEvent('response.output_item.done', {
    output_index: 1,
    item: { type: 'message', role: 'assistant', status: 'completed' },
  });
  serve(new Response(textDone + metadata + terminal, { headers }));
  expect(await turn()).toMatchObject({ text: 'ready' });
});

it.each([
  [429, { code: 'credit_balance_exhausted' }, 'quota'],
  [429, { type: 'insufficient_quota', code: null }, 'quota'],
  [402, { code: 'insufficient_quota' }, 'quota'],
  [402, { code: 'other' }, 'payment-required'],
  [429, { type: 'usage_limit_reached' }, 'usage-limit'],
  [429, { code: 'rate_limit_exceeded' }, 'rate-limit'],
  [429, { code: 'unrecognized', message: 'insufficient_quota' }, 'rate-limit'],
  [401, { code: 'insufficient_quota' }, 'auth-unavailable'],
] as const)('classifies HTTP %s with %j as %s without retaining provider diagnostics', async (status, fields, kind) => {
  const sent = serve(Response.json({ error: { message: 'private diagnostic', ...fields } }, { status }));
  const failure = await turn().catch((error: unknown) => error);
  expect(failure).toMatchObject({ kind, message: kind, httpStatus: status });
  expect(JSON.stringify(failure)).not.toMatch(/diagnostic|insufficient_quota|unrecognized/);
  expect(sent).toHaveBeenCalledOnce();
});

it('falls back to the HTTP status when a refusal body exceeds the diagnostic limit', async () => {
  serve(Response.json({ error: { code: 'insufficient_quota', message: 'x'.repeat(65536) } }, { status: 429 }));
  await expect(turn()).rejects.toMatchObject({ kind: 'rate-limit', httpStatus: 429 });
});

it.each([
  [frame('response.failed', { error: { code: 'credit_balance_exhausted' } }), 'quota'],
  [outputEvent('response.failed', { response: { status: 'failed' }, error: { type: 'insufficient_quota' } }), 'quota'],
  [outputEvent('error', { error: { code: 'insufficient_quota' } }), 'quota'],
  [outputEvent('error', { code: 'usage_limit_reached' }), 'usage-limit'],
  [outputEvent('error', { code: 'rate_limit_exceeded' }), 'rate-limit'],
] as const)('recognizes a provider limit on a successful HTTP stream (%s)', async (failure, kind) => {
  const sent = serve(new Response(textDone + failure + terminal, { headers }));
  await expect(turn()).rejects.toMatchObject({ kind, message: kind, httpStatus: 200 });
  expect(sent).toHaveBeenCalledOnce();
});

it('accepts a completed Responses JSON document returned instead of an event stream', async () => {
  const sent = serve(Response.json({ object: 'response', ...answer }));
  expect(await turn()).toEqual({ model: 'served', text: 'Hi 🌎' });
  expect(sent).toHaveBeenCalledOnce();
});

it.each(['application/json', 'application/vnd.provider+json; charset=utf-8'])(
  'reads completed %s output without a redundant object tag',
  async (type) => {
    serve(Response.json(answer, { headers: { 'content-type': type } }));
    expect(await turn()).toEqual({ model: 'served', text: 'Hi 🌎' });
  },
);

it.each([{ status: 'completed' }, { ...answer, object: 'other' }, { ...answer, output: [{}] }])(
  'rejects unrecognized or malformed completed documents',
  async (document) => {
    serve(Response.json(document));
    await expect(turn()).rejects.toMatchObject({ kind: 'incomplete' });
  },
);

it('preserves a native plan limit on a successful JSON response without exposing provider details', async () => {
  serve(
    Response.json(
      { error: { code: 'usage_limit_reached', message: 'private' } },
      { headers: { 'content-type': 'application/problem+json' } },
    ),
  );
  const result = await turn().catch((error: unknown) => error);
  expect(result).toMatchObject({ kind: 'usage-limit', httpStatus: 200 });
  expect(JSON.stringify(result)).not.toContain('private');
});

it('preserves a top-level provider quota code on HTTP 200', async () => {
  serve(Response.json({ code: 'insufficient_quota', message: 'private diagnostic' }));
  await expect(turn()).rejects.toMatchObject({ kind: 'quota', httpStatus: 200 });
});

it.each(['in_progress', 'incomplete', 'failed', undefined])(
  'never accepts JSON output with status %s',
  async (status) => {
    serve(Response.json({ object: 'response', ...answer, status }));
    await expect(turn()).rejects.toMatchObject({ kind: 'incomplete', httpStatus: 200 });
  },
);

it('reads a named SSE event when its data omits the redundant type', async () => {
  serve(new Response('event: response.completed\ndata: ' + JSON.stringify({ response: answer }) + '\n\n', { headers }));
  expect(await turn()).toEqual({ model: 'served', text: 'Hi 🌎' });
});

it.each([
  ['quota', 'data: {"error":{"type":"insufficient_quota"}}\n\n'],
  ['usage-limit', 'event: error\ndata: {"code":"usage_limit_reached"}\n\n'],
  ['rate-limit', 'event: response.failed\ndata: {"response":{"error":{"code":"rate_limit_exceeded"}}}\n\n'],
] as const)('recognizes %s without a JSON event type and does not release earlier output', async (kind, failure) => {
  const sent = serve(new Response(textDone + failure + terminal, { headers }));
  await expect(turn()).rejects.toMatchObject({ kind, httpStatus: 200 });
  expect(sent).toHaveBeenCalledOnce();
});

it.each([
  ['media-type', () => new Response('<html>private diagnostic</html>')],
  ['json', () => new Response('data: {private\n\n', { headers })],
  ['encoding', () => new Response(Uint8Array.of(0xff), { headers })],
  ['too-large', () => new Response('x'.repeat(4 * 1024 * 1024 + 1), { headers })],
  ['event', () => new Response('data: {"private":"diagnostic"}\n\n', { headers })],
  ['output', () => new Response(frame('response.completed', { output: 'private' }), { headers })],
  ['provider', () => Response.json({ error: { message: 'private diagnostic' } })],
] as const)('reports the safe %s failure stage for HTTP 200', async (reason, response) => {
  const sent = serve(response());
  const failure = await turn().catch((error: unknown) => error);
  expect(failure).toMatchObject({ kind: 'incomplete', reason, httpStatus: 200 });
  expect(JSON.stringify(failure)).not.toMatch(/private|diagnostic/);
  expect(sent).toHaveBeenCalledOnce();
});

it.each(['text/plain; charset=utf-8', 'application/octet-stream', undefined])(
  'validates a split event stream labeled %s without waiting for EOF',
  async (type) => {
    const cancelled = vi.fn();
    const source = '\uFEFF\r\n: ping\r\n\r\n' + frame('response.completed', answer);
    const body = new ReadableStream<Uint8Array>({
      start(controller) {
        for (const byte of new TextEncoder().encode(source)) controller.enqueue(Uint8Array.of(byte));
      },
      cancel: cancelled,
    });
    const sent = serve(new Response(body, { headers: type ? { 'content-type': type } : {} }));
    expect(await turn()).toEqual({ model: 'served', text: 'Hi 🌎' });
    expect(cancelled).toHaveBeenCalledOnce();
    expect(sent).toHaveBeenCalledOnce();
  },
);

it('requires a complete Responses document even with generic labeling', async () => {
  for (const status of ['completed', 'in_progress']) {
    const document = JSON.stringify({ object: 'response', ...answer, status }, null, 2);
    serve(new Response(new TextEncoder().encode(' \n' + document)));
    if (status === 'completed') expect(await turn()).toEqual({ model: 'served', text: 'Hi 🌎' });
    else await expect(turn()).rejects.toMatchObject({ reason: 'output' });
  }
});

it.each([
  ['truncated', textDone],
  ['too-large', ' '.repeat(4 * 1024 * 1024) + terminal],
  ['media-type', 'private plain text\n\n' + frame('response.completed', answer)],
  ['media-type', ': comment\n<html>private</html>\n\n' + frame('response.completed', answer)],
  ['mismatch', frame('response.created', { id: 'other' }) + frame('response.completed', answer)],
] as const)('rejects %s in a generically labeled response without leaking content', async (reason, body) => {
  const sent = serve(new Response(body));
  const failure = await turn().catch((error: unknown) => error);
  expect(failure).toMatchObject({ kind: 'incomplete', reason, httpStatus: 200 });
  expect(JSON.stringify(failure)).not.toMatch(/private|ready/);
  expect(sent).toHaveBeenCalledOnce();
});

it.each([
  ['missing-type', undefined],
  ['unsupported-type', 'application/x-private; secret=private'],
] as const)('classifies %s without exposing arbitrary headers or text', async (reason, type) => {
  const sent = serve(
    new Response(new TextEncoder().encode('private'), { headers: type ? { 'content-type': type } : {} }),
  );
  const failure = await turn().catch((error: unknown) => error);
  expect(failure).toMatchObject({ kind: 'incomplete', reason, httpStatus: 200 });
  expect(JSON.stringify(failure)).not.toContain('private');
  expect(sent).toHaveBeenCalledOnce();
});

it.each([
  ['usage-limit', 'data: {"type":"error","error":{"code":"usage_limit_reached"}}\n\n'],
  ['quota', frame('response.failed', { error: { code: 'insufficient_quota' } })],
  ['incomplete', frame('response.failed', { error: { message: 'private' } })],
])('drains a gateway %s before reporting the error without releasing subsequent output', async (kind, failure) => {
  const cancel = vi.fn();
  const delta = vi.fn();
  const completed = vi.fn();
  const stream = new ReadableStream<Uint8Array>({
    start(controller) {
      controller.enqueue(new TextEncoder().encode(failure));
    },
    pull(controller) {
      controller.enqueue(
        new TextEncoder().encode(outputEvent('response.output_text.delta', { delta: 'private' }) + terminal),
      );
      controller.close();
    },
    cancel,
  });
  const request = serve(new Response(stream, { headers: { ...headers, 'x-trogonai-upstream': '1' } }));
  await expect(planTurn(send, 'requested', signal, completed, delta)).rejects.toMatchObject({ kind, httpStatus: 200 });
  expect(cancel).not.toHaveBeenCalled();
  expect(delta).not.toHaveBeenCalled();
  expect(completed).not.toHaveBeenCalled();
  expect(request).toHaveBeenCalledOnce();
});
