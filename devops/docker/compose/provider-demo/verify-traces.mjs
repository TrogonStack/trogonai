import { ok } from 'node:assert/strict';
import { setTimeout as delay } from 'node:timers/promises';

const gateway = 'trogonai-llm-gateway';
const outcome = 'trogonai.stream.outcome';
const output = 'trogonai.stream.output_kind';
const invocation = 'trogonai.relay.invocation';
const tokens = ['input_tokens', 'output_tokens', 'cache_read.input_tokens', 'reasoning.output_tokens'];

export function readSpans(run, ...args) {
  const raw = run(['run', '--rm', '--no-deps', '-T', 'trace-reader', '--json', ...args]);
  ok(
    !/private partial|private provider detail|fixture-|ready|Bearer |keep native fields|traceparent|tracestate|baggage/i.test(
      raw,
    ),
    'Private request or response data in provider diagnostics',
  );
  return JSON.parse(raw);
}

// The two SDKs and three signals export independently.
async function exported(run, ready, ...args) {
  const deadline = performance.now() + 20000;
  let rows;
  do {
    rows = readSpans(run, ...args);
    if (ready(rows)) return rows;
    await delay(500);
  } while (performance.now() < deadline);
  const summary = Object.create(null);
  for (const row of rows) {
    const key = row.service + ' ' + (row.name ?? 'log') + ' ' + (row.attributes[outcome] ?? 'unknown');
    summary[key] = (summary[key] ?? 0) + 1;
  }
  throw new Error('Missing exported telemetry. Counts by service, operation and result ' + JSON.stringify(summary));
}

function child(spans, parent, name) {
  return spans.find(
    (s) => s.traceId === parent.traceId && s.parentSpanId === parent.spanId && s.name === name && s.service === gateway,
  );
}

function verifyHttp(span, name, status, disconnected = false) {
  const [method, route] = name.split(' ');
  const kind = route ? 'SERVER' : 'CLIENT';
  ok(span?.name === name && span.kind === kind, 'Expected HTTP ' + kind + ' ' + name);
  const fields = span.attributes;
  ok(
    fields['http.request.method'] === method && fields['http.route'] === route,
    'Incorrect method or route on ' + name,
  );
  if (route) ok(fields['network.protocol.version'] === '1.1', 'Missing server HTTP version for ' + name);
  ok(fields['http.response.status_code'] === status, 'Expected HTTP ' + status + ' on ' + name);
  const error = disconnected || status >= (route ? 500 : 400);
  ok(span.status === (error ? 'ERROR' : 'UNSET'), 'Wrong HTTP span status for ' + name + ' ' + status);
  const expectedError = disconnected ? fields[outcome] : error ? String(status) : undefined;
  ok(fields['error.type'] === expectedError, 'Wrong HTTP error type for ' + name + ' ' + status);
  ok(!Object.keys(fields).some((key) => key.startsWith('gen_ai.')), 'GenAI labels or usage on HTTP span ' + name);
}

function verifyInference(spans, root, expected, kind) {
  const chat = child(spans, root, 'chat gpt-6');
  ok(chat?.kind === 'CLIENT', 'Missing gateway inference client');
  const a = chat.attributes;
  ok(
    a['gen_ai.operation.name'] === 'chat' &&
      a['gen_ai.provider.name'] === 'openai' &&
      a['openai.api.type'] === 'responses' &&
      a['gen_ai.request.model'] === 'gpt-6' &&
      a['gen_ai.request.stream'] === true,
    'Incorrect OpenAI Responses conventions',
  );
  ok(a[outcome] === expected && a[output] === kind, 'Incorrect inference result for ' + expected);
  const failed = expected !== 'completed';
  ok(chat.status === (failed ? 'ERROR' : 'UNSET') && Boolean(a['error.type']) === failed, 'Incorrect inference status');
  if (kind === 'text') {
    ok(a['gen_ai.response.model'] === 'gpt-6', 'Missing returned model');
    for (const key of tokens) ok(a['gen_ai.usage.' + key] === 1, 'Missing provider-reported ' + key);
    const seconds = a['gen_ai.response.time_to_first_chunk'];
    ok(seconds >= 0 && seconds * 1000 <= chat.durationMs + 1, 'Expected first output within the inference');
  }
  if (failed) ok(!tokens.some((key) => 'gen_ai.usage.' + key in a), 'Invented usage on failed fixture');
  return chat;
}

function verifyRoute(spans, root, expected, kind) {
  for (const name of ['authenticate request', 'authorize request', 'authorize connection', 'check grant']) {
    ok(child(spans, root, name)?.attributes[outcome] === 'succeeded', 'Missing successful ' + name);
  }
  const ref = root.attributes[invocation];
  ok(ref, 'Expected the same short invocation reference as the ledger');
  const discovery = root.name.endsWith('/models');
  const parent = discovery ? root : verifyInference(spans, root, expected, kind);
  const dispatch = spans.find(
    (s) =>
      s.traceId === root.traceId &&
      s.parentSpanId === parent.spanId &&
      s.name === 'dispatch request' &&
      s.attributes[invocation] === ref,
  );
  ok(
    dispatch && child(spans, dispatch, 'acquire credential')?.attributes[outcome] === 'succeeded',
    'Missing broker acquisition under dispatch',
  );
  const method = discovery ? 'GET' : 'POST';
  const status = expected === 'rejected' ? 200 : root.attributes['http.response.status_code'];
  verifyHttp(child(spans, dispatch, method), method, status);
}

function verifyStopped(spans, root) {
  ok(
    !spans.some(
      (s) =>
        s.traceId === root.traceId &&
        (s.name.startsWith('chat') || ['dispatch request', 'acquire credential', 'GET', 'POST'].includes(s.name)),
    ),
    'Duplicate or denied worker request reached inference, dispatch or custody',
  );
}

function consoleRoot(spans, trace, route) {
  const client = spans.find((s) => s.traceId === trace.id && s.service === 'trogonai-console');
  verifyHttp(client, 'POST', trace.httpStatus);
  const root = child(spans, client, route);
  verifyHttp(root, route, trace.httpStatus);
  ok(root.attributes['trogonai.caller'] === 'console', 'Missing Console parent');
  return { client, root };
}

export async function verifyDiscovery(run, trace) {
  const route = 'POST /auth/chatgpt/models';
  const spans = await exported(
    run,
    (all) =>
      all.some((s) => s.traceId === trace.id && s.name === route) &&
      all.some((s) => s.traceId === trace.id && s.service === 'trogonai-console'),
  );
  const { root } = consoleRoot(spans, trace, route);
  ok(!spans.some((s) => s.traceId === trace.id && s.name.startsWith('chat')), 'Model discovery triggered inference');
  verifyRoute(spans, root);
  const unauthenticated = spans.filter(
    (s) => s.attributes['trogonai.caller'] === 'worker' && s.attributes[outcome] === 'unauthorized',
  );
  ok(unauthenticated.length === 3, 'Expected a trace for each failed worker authentication');
  for (const request of unauthenticated) {
    verifyHttp(request, 'GET /v1/models', 401);
    ok(
      child(spans, request, 'authenticate request')?.attributes[outcome] === 'failed' &&
        !child(spans, request, 'authorize request'),
      'Failed worker authentication should stop before authorization',
    );
    verifyStopped(spans, request);
  }
}

async function verifyLogs(run, roots) {
  const logs = await exported(run, (all) => roots.every((r) => all.some((log) => log.traceId === r.traceId)), '--logs');
  for (const root of roots) {
    const matches = logs.filter((log) => log.traceId === root.traceId && log.spanId === root.spanId);
    ok(
      matches.length === 1 &&
        matches[0].body === 'gateway request finished' &&
        matches[0].attributes[outcome] === root.attributes[outcome],
      'Expected one status log correlated with gateway HTTP span for ' + root.attributes[outcome],
    );
  }
}

async function verifyMetrics(run, success) {
  const counters = tokens.map((key) => 'gen_ai.client.inference.usage.' + key);
  const durations = [
    'http.server.request.duration',
    'gen_ai.client.inference.duration',
    'gen_ai.client.inference.time_to_first_chunk',
    'gen_ai.client.inference.time_per_output_chunk',
  ];
  const expected = [...durations, ...counters];
  const fresh = (point) => point.recordedAt >= success.startedAt;
  const points = await exported(
    run,
    (all) => expected.every((name) => all.some((p) => p.name === name && fresh(p))),
    '--metrics',
  );
  for (const name of expected) {
    const http = name === 'http.server.request.duration';
    ok(
      points.some((p) => {
        if (p.name !== name || !fresh(p) || p.service !== gateway) return false;
        const a = p.attributes;
        if (http)
          return (
            p.count > 0 &&
            p.unit === 's' &&
            a['http.route'] === '/v1/responses' &&
            a['http.response.status_code'] === 200
          );
        if (
          a['gen_ai.operation.name'] !== 'chat' ||
          a['gen_ai.provider.name'] !== 'openai' ||
          a['gen_ai.request.model'] !== 'gpt-6'
        )
          return false;
        return counters.includes(name)
          ? p.value >= 1 && p.unit === '{token}'
          : p.count > 0 && p.sum >= 0 && p.unit === 's';
      }),
      'Missing current fixture metric ' + name,
    );
  }
  ok(
    points.every((point) => !(invocation in point.attributes)),
    'Invocation was used as a metric dimension',
  );
}

export async function verifyConsole(run, requests, rows) {
  const route = 'POST /auth/chatgpt/test';
  const spans = await exported(run, (all) =>
    requests.every(
      ([trace]) =>
        all.some((s) => s.traceId === trace.id && s.service === 'trogonai-console') &&
        all.some((s) => s.traceId === trace.id && s.name === route),
    ),
  );
  const roots = [];
  for (const [trace, expected, kind] of requests) {
    const { client, root } = consoleRoot(spans, trace, route);
    roots.push(root);
    ok(trace.outputKind === kind, 'Console trace showed an incorrect output kind for ' + expected);
    if (kind === 'text') ok(trace.inputTokens === 1 && trace.outputTokens === 1, 'Missing Console token counts');
    for (const span of [client, root]) {
      ok(
        span.attributes[outcome] === expected && span.attributes[output] === kind,
        'Wrong ' + span.service + ' outcome for ' + expected,
      );
    }
    verifyRoute(spans, root, expected, kind);
    const claimed = rows.find(
      (row) =>
        row.event === 'InvocationClaimed' &&
        row.operation === 'responses' &&
        row.correlation === root.attributes[invocation],
    );
    ok(
      claimed && rows.some((r) => r.event === 'InvocationTerminal' && r.relay === claimed.relay),
      'Gateway trace did not join to the response in the relay ledger',
    );
    if (expected === 'unauthorized') {
      const dispatches = spans.filter((s) => s.name === 'dispatch request' && s.traceId === root.traceId);
      ok(
        dispatches.length === 2 &&
          dispatches.every(
            (s) =>
              rows.some((r) => r.event === 'InvocationClaimed' && r.correlation === s.attributes[invocation]) &&
              child(spans, s, 'acquire credential'),
          ),
        'Expected separate custody and dispatch for recovery',
      );
    }
  }
  await verifyLogs(run, roots);
}

export async function verifyCodex(run, prefix, status) {
  ok(/^[0-9a-f]{16}$/.test(prefix), 'Bridge did not receive a short gateway lookup');
  const spans = await exported(run, (all) => all.some((s) => s.kind === 'SERVER'), prefix);
  const roots = spans.filter((span) => span.kind === 'SERVER');
  const root = roots[0];
  ok(
    roots.length === 1 && root.traceId.startsWith(prefix) && !root.parentSpanId,
    'Expected an independent trace selected by the gateway',
  );
  ok(
    root.attributes['trogonai.client.name'] === 'codex' && root.attributes['trogonai.caller'] === 'worker',
    'Missing Codex label on worker trace',
  );
  verifyHttp(root, 'POST /v1/responses', status);
  if (status === 200) verifyRoute(spans, root, 'completed', 'text');
  else verifyStopped(spans, root);
  return root.attributes[invocation];
}

export async function verifyWorkers(run, baseline) {
  const previous = new Set(baseline.map((s) => s.traceId));
  const workers = (spans) =>
    spans.filter((s) => !previous.has(s.traceId) && s.attributes['trogonai.caller'] === 'worker');
  const spans = await exported(run, (all) => workers(all).length >= 8);
  const fresh = workers(spans);
  ok(
    fresh.every((root) => !root.attributes['trogonai.client.name']),
    'Plain worker marked as Codex',
  );
  for (const [name, result, status, kind] of [
    ['POST /v1/responses', 'completed', 200, 'text'],
    ['GET /v1/models', 'completed', 200],
    ['POST /v1/responses', 'denied', 403],
    ['GET /v1/models', 'denied', 403],
    ['POST /v1/responses', 'duplicate', 409],
    ['POST /v1/responses', 'usage_limit', 200],
    ['POST /v1/responses', 'incomplete', 200],
  ]) {
    const root = fresh.find((s) => s.name === name && s.attributes[outcome] === result);
    ok(root?.service === gateway && !root.parentSpanId, 'Missing independent worker trace for ' + name + ' ' + result);
    verifyHttp(root, name, status);
    if (status === 403)
      ok(
        child(spans, root, 'authorize request')?.attributes[outcome] === 'failed',
        'Expected a worker authorization denial',
      );
    if (status === 200) verifyRoute(spans, root, result, kind);
    else verifyStopped(spans, root);
  }
  const cancelled = fresh.find((s) => ['interrupted', 'cancelled'].includes(s.attributes[outcome]));
  ok(cancelled, 'Expected a worker cancellation');
  verifyHttp(cancelled, 'POST /v1/responses', 200, true);
  verifyInference(spans, cancelled, cancelled.attributes[outcome]);
  await verifyLogs(run, fresh);
  await verifyMetrics(
    run,
    fresh.find((s) => s.attributes[output] === 'text'),
  );
}
