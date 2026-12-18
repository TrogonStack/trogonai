import { SpanKind, SpanStatusCode } from '@opentelemetry/api';
import { InMemorySpanExporter } from '@opentelemetry/sdk-trace';
import { expect, it } from 'vitest';

import { PlanRequestError, planTurn } from '../plan-responses';
import { authorizationTraces, planTracerProvider, planTraces } from './plan-traces';

it.each([429, 200])('correlates a failed plan request with its exported span after HTTP %s', async (status) => {
  const exporter = new InMemorySpanExporter();
  const provider = planTracerProvider(exporter, {
    organization: 'acme',
    environment: 'staging',
    displayName: 'Acme AI',
  });
  try {
    const traces = planTraces(provider.getTracer('test'));
    const { trace } = await traces.run({ operation: 'responses', model: 'plan-model' }, async () => {
      throw new PlanRequestError('quota', undefined, status);
    });
    await provider.forceFlush();
    const [span] = exporter.getFinishedSpans();
    expect(span.spanContext().traceId).toBe(trace.id);
    expect(span.status).toEqual({ code: status === 200 ? SpanStatusCode.UNSET : SpanStatusCode.ERROR });
    expect(span.name).toBe('POST');
    expect(span.kind).toBe(SpanKind.CLIENT);
    expect(span.resource.attributes['service.name']).toBe('trogonai-console');
    expect(span.resource.attributes['deployment.environment.name']).toBe('staging');
    expect(span.resource.attributes['trogonai.organization.id']).toBe('acme');
    expect(span.attributes).toEqual({
      'http.request.method': 'POST',
      'url.scheme': 'http',
      'trogonai.stream.outcome': 'quota',
      'http.response.status_code': status,
      ...(status >= 400 && { 'error.type': String(status) }),
    });
    expect(span.events).toHaveLength(0);
    expect(traces.recent).toEqual([trace]);
  } finally {
    await provider.shutdown();
  }
});

async function observe(response: Response) {
  const exporter = new InMemorySpanExporter();
  const provider = planTracerProvider(exporter);
  try {
    const traces = planTraces(provider.getTracer('test'));
    const model = 'private-model';
    let parent;
    const { trace } = await traces.run({ operation: 'responses', model }, ({ viaGateway, completed, traceparent }) => {
      parent = traceparent;
      viaGateway();
      return planTurn(async () => response, model, new AbortController().signal, completed);
    });
    await provider.forceFlush();
    const [span] = exporter.getFinishedSpans();
    expect(span.spanContext().traceId).toBe(trace.id);
    expect(parent).toBe(`00-${trace.id}-${span.spanContext().spanId}-01`);
    expect(span.parentSpanContext).toBeUndefined();
    expect(span.events).toEqual([]);
    expect(JSON.stringify([span.name, span.attributes, span.status, span.resource.attributes])).not.toContain(
      'private',
    );
    expect(span.attributes['trogonai.gateway']).toBe('llm-gateway');
    return { span, trace };
  } finally {
    await provider.shutdown();
  }
}

function frame(type: string, fields: object) {
  return 'data: ' + JSON.stringify({ type, ...fields }) + '\n\n';
}

const headers = { 'Content-Type': 'text/event-stream', 'x-trogonai-upstream': '1' };
const terminal = frame('response.completed', {
  response: { id: 'private-id', output: [], usage: { input_tokens: 13, output_tokens: 0, extra: 'private-usage' } },
});

it.each([
  ['text', frame('response.output_text.done', { text: 'private-text' })],
  ['non_text', frame('response.output_item.done', { item: { type: 'function_call', arguments: 'private-call' } })],
  ['empty', ''],
])('classifies %s output and safe token usage on a confirmed completed stream', async (kind, source) => {
  const { span, trace } = await observe(new Response(source + terminal, { headers }));
  expect(trace).toMatchObject({ inputTokens: 13, outputTokens: 0 });
  expect(span.attributes).toEqual({
    'http.request.method': 'POST',
    'url.scheme': 'http',
    'trogonai.gateway': 'llm-gateway',
    'http.response.status_code': 200,
    'trogonai.stream.outcome': 'completed',
    'trogonai.stream.output_kind': kind,
  });
});

it.each([-1, 1.2, 'private-count', Number.MAX_SAFE_INTEGER + 1])(
  'ignores an invalid usage count (%s) without changing a valid JSON completion',
  async (invalid) => {
    const { span, trace } = await observe(
      Response.json({
        status: 'completed',
        output: [{ type: 'function_call', arguments: 'private' }],
        usage: { input_tokens: invalid, output_tokens: 4 },
      }),
    );
    expect(span.attributes['trogonai.stream.outcome']).toBe('completed');
    expect(span.attributes['trogonai.stream.output_kind']).toBe('non_text');
    expect(trace.inputTokens).toBeUndefined();
    expect(trace.outputTokens).toBe(4);
  },
);

it.each([
  ['quota', frame('error', { code: 'insufficient_quota', message: 'private-reason' }), undefined],
  ['usage_limit', frame('response.failed', { response: { error: { code: 'usage_limit_reached' } } }), undefined],
  ['provider_error', frame('response.failed', { message: 'private-error' }), 'provider'],
  ['incomplete', frame('response.output_text.delta', { delta: 'private-partial' }), 'truncated'],
] as const)('classifies HTTP 200 stream failure %s without a completion', async (kind, source, reason) => {
  const { span } = await observe(new Response(source, { headers }));
  expect(span.status.code).toBe(SpanStatusCode.UNSET);
  expect(span.attributes['error.type']).toBeUndefined();
  expect(span.attributes['trogonai.stream.outcome']).toBe(kind);
  expect(span.attributes['http.response.status_code']).toBe(200);
  expect(span.attributes['trogonai.stream.failure_reason']).toBe(reason);
  expect(span.attributes['trogonai.stream.output_kind']).toBeUndefined();
  expect(span.attributes['gen_ai.usage.input_tokens']).toBeUndefined();
});

it('withholds success metadata if transfer fails after the terminal frame', async () => {
  const stream = new ReadableStream<Uint8Array>({
    start(controller) {
      controller.enqueue(new TextEncoder().encode(terminal));
    },
    pull(controller) {
      controller.error(new Error('private-failure'));
    },
  });
  const { span } = await observe(new Response(stream, { headers }));
  expect(span.attributes['trogonai.stream.outcome']).toBe('interrupted');
  expect(span.attributes['trogonai.stream.failure_reason']).toBe('truncated');
  expect(span.status.code).toBe(SpanStatusCode.ERROR);
  expect(span.attributes['error.type']).toBe('interrupted');
  expect(span.attributes['trogonai.stream.output_kind']).toBeUndefined();
  expect(span.attributes['gen_ai.usage.input_tokens']).toBeUndefined();
});

it.each([
  ['AbortError', false],
  ['AbortError', true],
  ['TimeoutError', false],
  ['TimeoutError', true],
] as const)('distinguishes %s with headers received = %s', async (name, headersReceived) => {
  const exporter = new InMemorySpanExporter();
  const provider = planTracerProvider(exporter);
  const controller = new AbortController();
  const abort = () => {
    controller.abort(new DOMException('private diagnostic', name));
    throw controller.signal.reason;
  };
  try {
    const traces = planTraces(provider.getTracer('test'));
    const model = 'private-model';
    const { trace } = await traces.run({ operation: 'responses', model }, () =>
      planTurn(
        async () => {
          if (!headersReceived) abort();
          return new Response(new ReadableStream<Uint8Array>({ pull: abort }), { headers });
        },
        model,
        controller.signal,
      ),
    );
    await provider.forceFlush();
    const [span] = exporter.getFinishedSpans();
    const timeout = name === 'TimeoutError';
    expect(span.status.code).toBe(timeout ? SpanStatusCode.ERROR : SpanStatusCode.UNSET);
    expect(span.attributes['error.type']).toBe(timeout ? 'timeout' : undefined);
    expect(span.attributes['trogonai.stream.outcome']).toBe(timeout ? 'incomplete' : 'cancelled');
    expect(span.attributes['trogonai.stream.failure_reason']).toBe(timeout ? 'timeout' : undefined);
    expect(span.attributes['http.response.status_code']).toBe(headersReceived ? 200 : undefined);
    expect(trace.error).toBe('incomplete');
    expect(JSON.stringify(span.attributes)).not.toContain('private');
  } finally {
    await provider.shutdown();
  }
});

it.each(['response.incomplete', 'response.cancelled'])(
  'records reported usage on %s without implying success',
  async (type) => {
    const response = { usage: { input_tokens: 21, output_tokens: 2 }, incomplete_details: { reason: 'private' } };
    const { span, trace } = await observe(new Response(frame(type, { response }), { headers }));
    expect(span.status.code).toBe(SpanStatusCode.UNSET);
    expect(span.attributes['trogonai.stream.outcome']).toBe('incomplete');
    expect(trace).toMatchObject({ inputTokens: 21, outputTokens: 2 });
    expect(span.attributes['trogonai.stream.output_kind']).toBeUndefined();
  },
);

it.each([
  [401, 'unauthorized'],
  [402, 'payment_required'],
  [429, 'rate_limited'],
  [503, 'provider_error'],
] as const)('exports a closed outcome and status for upstream HTTP %s', async (status, outcome) => {
  const { span } = await observe(Response.json({ error: { message: 'private' } }, { status }));
  expect(span.status.code).toBe(SpanStatusCode.ERROR);
  expect(span.attributes['error.type']).toBe(String(status));
  expect(span.attributes['trogonai.stream.outcome']).toBe(outcome);
  expect(span.attributes['http.response.status_code']).toBe(status);
});

it('keeps a relay refusal separate from the provider status', async () => {
  const { span } = await observe(
    new Response('private-relay-diagnostic', { status: 502, headers: { 'trogon-relay-rejected-status': '200' } }),
  );
  expect(span.status.code).toBe(SpanStatusCode.ERROR);
  expect(span.attributes['trogonai.stream.outcome']).toBe('rejected');
  expect(span.attributes['http.response.status_code']).toBe(502);
  expect(span.attributes['error.type']).toBe('502');
  expect(span.attributes['trogonai.stream.failure_reason']).toBe('relay');
  expect(span.attributes['trogonai.stream.output_kind']).toBeUndefined();
});

it('keeps model discovery a plain HTTP client request', async () => {
  const exporter = new InMemorySpanExporter();
  const provider = planTracerProvider(exporter);
  try {
    const traces = planTraces(provider.getTracer('test'));
    await traces.run({ operation: 'models' }, async () => ['private-model']);
    await provider.forceFlush();
    const [span] = exporter.getFinishedSpans();
    expect(span.name).toBe('POST');
    expect(span.kind).toBe(SpanKind.CLIENT);
    expect(span.status.code).toBe(SpanStatusCode.UNSET);
    expect(span.attributes).toEqual({
      'http.request.method': 'POST',
      'http.response.status_code': 200,
      'url.scheme': 'http',
    });
  } finally {
    await provider.shutdown();
  }
});

it('bounds recent traces and excludes raw failures, results and unreported status codes', async () => {
  const provider = planTracerProvider();
  try {
    const traces = planTraces(provider.getTracer('test'));
    for (let i = 0; i < 11; i++) {
      await traces.run({ operation: 'models' }, async () => ['private result']);
    }
    await traces.run({ operation: 'responses', model: 'example' }, async () => {
      throw new Error('private diagnostics');
    });
    expect(traces.recent).toHaveLength(10);
    expect(traces.recent[0].error).toBe('unavailable');
    expect(traces.recent[0].httpStatus).toBeUndefined();
    expect(JSON.stringify(traces.recent)).not.toContain('private');
  } finally {
    await provider.shutdown();
  }
});

it('exports only bounded sign-in outcomes and never invents a provider response for a timeout', async () => {
  const exporter = new InMemorySpanExporter();
  const provider = planTracerProvider(exporter);
  try {
    const history = authorizationTraces(provider.getTracer('test'));
    const startedAt = Date.now() - 1200;
    for (let n = 0; n < 10; n++) history.failed('workspace', startedAt);
    history.failed('timeout', startedAt);
    await provider.forceFlush();
    const spans = exporter.getFinishedSpans();
    expect(spans).toHaveLength(11);
    const last = spans[10];
    expect(last.name).toBe('authorize ChatGPT');
    expect(last.attributes).toEqual({ 'error.type': 'timeout' });
    expect(last.status).toEqual({ code: SpanStatusCode.ERROR });
    expect(last.events).toEqual([]);
    expect(history.recent).toHaveLength(10);
    expect(history.recent[0]).toEqual({
      id: last.spanContext().traceId,
      operation: 'authorization',
      startedAt,
      durationMs: expect.any(Number),
      error: 'timeout',
    });
    expect(history.recent[0].durationMs).toBeGreaterThanOrEqual(1200);
    expect(history.recent[1].error).toBe('workspace');
  } finally {
    await provider.shutdown();
  }
});
