// Read OTLP JSON lines from the collector's private read-only volume.
import { closeSync, constants, fstatSync, openSync, readdirSync, readFileSync } from 'node:fs';
import { join } from 'node:path';

const gateway = 'trogonai-llm-gateway';
const services = new Set(['trogonai-console', gateway]);
const models = new Set([
  'gpt-6',
  'gpt-6.3-astra',
  'gpt-6.2-astra',
  'gpt-5.5',
  'gpt-5.4',
  'gpt-5.3-codex',
  'gpt-5.2-codex',
  'gpt-4.1',
  'gpt-4.1-2025-04-14',
]);
const routes = new Set([
  '/v1/responses',
  '/v1/models',
  '/auth/chatgpt/test',
  '/auth/chatgpt/models',
  '/v1/messages',
  '/v1/messages/count_tokens',
]);
const durations = new Set([
  'http.server.request.duration',
  'gen_ai.client.inference.duration',
  'gen_ai.client.inference.time_to_first_chunk',
  'gen_ai.client.inference.time_per_output_chunk',
]);
const tokenKinds = ['input_tokens', 'output_tokens', 'cache_read.input_tokens', 'reasoning.output_tokens'];
const counters = new Set(tokenKinds.map((k) => 'gen_ai.client.inference.usage.' + k));
const tokenAttributes = new Set(tokenKinds.map((k) => 'gen_ai.usage.' + k));
const scopes = new Set(['trogonai.llm.gateway', 'trogonai.console.chatgpt']);
const logBody = 'gateway request finished';
const kinds = new Map([
  [1, 'INTERNAL'],
  [2, 'SERVER'],
  [3, 'CLIENT'],
]);
const statuses = new Map([
  [0, 'UNSET'],
  [1, 'OK'],
  [2, 'ERROR'],
]);
const operations = new Set([
  ...Array.from(routes, (route) => (route === '/v1/models' ? 'GET ' : 'POST ') + route),
  ...Array.from(models, (model) => 'chat ' + model),
  'chat',
  'POST',
  'GET',
  'generate response',
  'list models',
  'authenticate request',
  'authorize request',
  'acquire credential',
  'dispatch request',
  'authorize connection',
  'check grant',
  'authorize ChatGPT',
]);

const results = [
  'incomplete',
  'quota',
  'usage_limit',
  'rate_limited',
  'unauthorized',
  'payment_required',
  'provider_error',
  'denied',
  'unavailable',
  'cancelled',
  'interrupted',
  'rejected',
  'invalid',
  'duplicate',
  'failed',
  'reconnect',
];

// Keep older files and unexpected payloads behind the same privacy boundary.
const labels = new Map([
  ['gen_ai.provider.name', new Set(['openai'])],
  ['gen_ai.operation.name', new Set(['chat', 'responses', 'list_models', 'models'])],
  ['gen_ai.request.model', models],
  ['gen_ai.response.model', models],
  ['openai.api.type', new Set(['responses'])],
  ['http.request.method', new Set(['GET', 'POST'])],
  ['http.route', routes],
  ['url.scheme', new Set(['http', 'https'])],
  ['network.protocol.version', new Set(['1.0', '1.1', '2', '3'])],
  ['trogonai.client.name', new Set(['codex'])],
  ['trogonai.caller', new Set(['console', 'worker', 'standalone'])],
  ['trogonai.gateway', new Set(['llm-gateway'])],
  ['trogonai.stream.outcome', new Set([...results, 'completed', 'succeeded'])],
  ['trogonai.stream.output_kind', new Set(['text', 'non_text', 'empty'])],
  [
    'trogonai.stream.failure_reason',
    new Set([
      'provider',
      'relay',
      'format',
      'media-type',
      'missing-type',
      'unsupported-type',
      'json',
      'event',
      'output',
      'too-large',
      'encoding',
      'truncated',
      'timeout',
      'mismatch',
    ]),
  ],
  [
    'error.type',
    new Set([
      ...results,
      'auth-recovered',
      'auth-unavailable',
      'auth-rejected',
      'payment-required',
      'usage-limit',
      'rate-limit',
      'workspace',
      'timeout',
      'changed',
      'expired',
      'scope',
      'registration',
      'mismatch',
      'busy',
    ]),
  ],
]);

function hex(value, length) {
  return typeof value === 'string' && value.length === length && /^[a-f0-9]+$/.test(value);
}

function unsigned(value) {
  if (!['string', 'number'].includes(typeof value) || !/^\d{1,16}$/.test(value)) return;
  const count = Number(value);
  if (Number.isSafeInteger(count)) return count;
}

const dimensions = new Set([
  'gen_ai.provider.name',
  'gen_ai.operation.name',
  'gen_ai.request.model',
  'gen_ai.response.model',
  'gen_ai.request.stream',
  'openai.api.type',
  'http.request.method',
  'http.route',
  'http.response.status_code',
  'url.scheme',
  'network.protocol.version',
  'error.type',
  'trogonai.stream.outcome',
]);

function attributes(entries, permitted) {
  const fields = {};
  for (const { key, value } of entries ?? []) {
    if (permitted && !permitted.has(key)) continue;
    const label = value.stringValue;
    if (labels.get(key)?.has(label) || (key === 'trogonai.relay.invocation' && hex(label, 16))) fields[key] = label;
    if (key === 'error.type' && typeof label === 'string' && /^[45]\d\d$/.test(label)) fields[key] = label;
    if (key === 'gen_ai.request.stream' && value.boolValue === true) fields[key] = true;
    const seconds = value.doubleValue;
    if (key === 'gen_ai.response.time_to_first_chunk' && Number.isFinite(seconds) && seconds >= 0 && seconds <= 86400)
      fields[key] = seconds;
    const count = unsigned(value.intValue);
    if (count === undefined) continue;
    if (key === 'http.response.status_code' && count >= 100 && count <= 599) fields[key] = count;
    if (tokenAttributes.has(key)) fields[key] = count;
  }
  return fields;
}

function serviceName(group) {
  return group.resource?.attributes?.find((a) => a.key === 'service.name')?.value?.stringValue;
}

function timestamp(time) {
  if (typeof time === 'string' && /^\d{1,20}$/.test(time) && BigInt(time) > 0n)
    return new Date(Number(BigInt(time) / 1000000n)).toISOString();
}

const outcomeKey = 'trogonai.stream.outcome';
const logFields = new Set([outcomeKey]);

function* logs(batch) {
  for (const group of batch.resourceLogs ?? []) {
    if (serviceName(group) !== gateway) continue;
    for (const scope of group.scopeLogs ?? []) {
      for (const log of scope.logRecords ?? []) {
        const { traceId, spanId } = log;
        if (log.body?.stringValue !== logBody || !hex(traceId, 32) || !hex(spanId, 16)) continue;
        const fields = attributes(log.attributes, logFields);
        const recordedAt = timestamp(log.timeUnixNano) ?? timestamp(log.observedTimeUnixNano);
        if (fields[outcomeKey] && recordedAt)
          yield { service: gateway, traceId, spanId, recordedAt, body: logBody, attributes: fields };
      }
    }
  }
}

function* metrics(batch) {
  for (const group of batch.resourceMetrics ?? []) {
    if (serviceName(group) !== gateway) continue;
    for (const scope of group.scopeMetrics ?? []) {
      for (const { name, unit, histogram, sum } of scope.metrics ?? []) {
        const duration = durations.has(name) && unit === 's';
        if (!duration && !(counters.has(name) && unit === '{token}' && sum?.isMonotonic === true)) continue;
        const series = duration ? histogram : sum;
        if (series?.aggregationTemporality !== 2) continue;
        for (const point of series.dataPoints ?? []) {
          const recordedAt = timestamp(point.timeUnixNano);
          if (!recordedAt) continue;
          const fields = attributes(point.attributes, dimensions);
          const base = { service: gateway, name, unit, recordedAt, attributes: fields };
          if (duration) {
            const count = unsigned(point.count);
            if (count !== undefined && Number.isFinite(point.sum) && point.sum >= 0)
              yield { ...base, count, sum: point.sum };
          } else {
            const value = unsigned(point.asInt);
            if (value !== undefined) yield { ...base, value };
          }
        }
      }
    }
  }
}

function* traces(batch) {
  for (const group of batch.resourceSpans) {
    const service = serviceName(group);
    if (!services.has(service)) continue;
    for (const scope of group.scopeSpans ?? []) {
      for (const span of scope.spans ?? []) {
        const { traceId, spanId, parentSpanId, name, startTimeUnixNano, endTimeUnixNano } = span;
        if (!operations.has(name) || !hex(traceId, 32) || !hex(spanId, 16)) continue;
        if (parentSpanId && !hex(parentSpanId, 16)) continue;
        if (![startTimeUnixNano, endTimeUnixNano].every((v) => typeof v === 'string' && /^\d{1,20}$/.test(v))) continue;
        const start = BigInt(startTimeUnixNano);
        const end = BigInt(endTimeUnixNano);
        if (!start || end < start) continue;
        yield {
          traceId,
          spanId,
          parentSpanId: parentSpanId || null,
          scope: scopes.has(scope.scope?.name) ? scope.scope.name : undefined,
          kind: kinds.get(span.kind),
          status: statuses.get(span.status?.code ?? 0),
          service,
          name,
          startedAt: new Date(Number(start / 1000000n)).toISOString(),
          durationMs: Number((end - start) / 1000n) / 1000,
          attributes: attributes(span.attributes),
        };
      }
    }
  }
}

function* readFile(path, project) {
  let fd;
  try {
    fd = openSync(path, constants.O_RDONLY | constants.O_NOFOLLOW | constants.O_NONBLOCK);
    const stat = fstatSync(fd);
    if (!stat.isFile() || stat.size > 4 * 1024 * 1024) throw new Error();
    for (const line of readFileSync(fd, 'utf8').split('\n')) {
      if (!line) continue;
      try {
        yield* project(JSON.parse(line));
      } catch {
        // A concurrent append or interrupted process can leave a partial batch.
      }
    }
  } catch (error) {
    if (error.code !== 'ENOENT') throw error;
  } finally {
    if (fd !== undefined) closeSync(fd);
  }
}

function metricSummary(points, json) {
  // OTLP's cumulative series repeat at every export. Never sum their snapshots.
  const latest = new Map();
  for (const point of points) {
    const key = JSON.stringify([point.name, Object.entries(point.attributes).sort()]);
    if (!latest.has(key) || point.recordedAt > latest.get(key).recordedAt) latest.set(key, point);
  }
  const rows = Array.from(latest.values());
  if (json) return JSON.stringify(rows);
  return (
    rows
      .map((point) =>
        [
          point.recordedAt,
          point.name,
          point.value === undefined ? 'count=' + point.count + ' sum=' + point.sum + 's' : point.value + ' tokens',
          ...Object.entries(point.attributes).map(([key, value]) => key + '=' + value),
        ].join('  '),
      )
      .join('\n') || 'No matching local metrics.'
  );
}

export function report(directory, args) {
  const flags = new Set(args);
  if (flags.size !== args.length) throw new Error('Repeated argument');
  const json = flags.delete('--json');
  const showLogs = flags.delete('--logs');
  const showMetrics = flags.delete('--metrics');
  const [selected, ...extra] = flags;
  if (
    extra.length ||
    (showLogs && showMetrics) ||
    (selected !== undefined && (showMetrics || !(hex(selected, 32) || hex(selected, 16))))
  )
    throw new Error('Invalid arguments');
  const signal = showLogs ? 'logs' : showMetrics ? 'metrics' : 'spans';
  const read = showLogs ? logs : showMetrics ? metrics : traces;
  const rows = [];
  for (const file of readdirSync(directory, { withFileTypes: true })) {
    if (!file.isFile() || /^(spans|metrics|logs)(?:-[\dT.-]+(?:-size)?)?\.jsonl$/.exec(file.name)?.[1] !== signal)
      continue;
    for (const row of readFile(join(directory, file.name), read)) {
      if (!selected || row.traceId.startsWith(selected)) rows.push(row);
    }
  }
  if (showMetrics) return metricSummary(rows, json);
  if (showLogs) {
    const recent = rows.sort((a, b) => b.recordedAt.localeCompare(a.recordedAt)).slice(0, json ? 1000 : 30);
    if (json) return JSON.stringify(recent);
    return (
      recent.map((log) => [log.recordedAt, log.traceId, log.body, log.attributes[outcomeKey]].join('  ')).join('\n') ||
      'No matching local logs.'
    );
  }
  return traceSummary(rows, json);
}

function traceSummary(spans, json) {
  spans.sort((a, b) => b.startedAt.localeCompare(a.startedAt));
  const traces = new Map();
  for (const span of spans) {
    if (!traces.has(span.traceId)) {
      if (traces.size === (json ? 100 : 10)) continue;
      traces.set(span.traceId, []);
    }
    traces.get(span.traceId).push(span);
  }
  if (json) return JSON.stringify(spans.filter((span) => traces.has(span.traceId)));
  if (!traces.size) return 'No matching local traces.';
  const lines = [];
  for (const [id, trace] of traces) {
    lines.push(trace.at(-1).startedAt + '  ' + id);
    for (const span of trace.reverse()) {
      const fields = span.attributes;
      const parts = [span.service, span.name, span.durationMs + 'ms'];
      if (span.kind) parts.push(span.kind, span.status);
      for (const [key, title] of [
        ['trogonai.caller', 'caller'],
        ['trogonai.client.name', 'client'],
        ['gen_ai.request.model', 'model'],
        ['gen_ai.response.model', 'response_model'],
        ['gen_ai.response.time_to_first_chunk', 'first_chunk_s'],
        ['http.response.status_code', 'HTTP'],
        ['trogonai.stream.outcome', 'outcome'],
        ['trogonai.stream.output_kind', 'output'],
        ['gen_ai.usage.input_tokens', 'input_tokens'],
        ['gen_ai.usage.output_tokens', 'output_tokens'],
        ['gen_ai.usage.cache_read.input_tokens', 'cached_tokens'],
        ['gen_ai.usage.reasoning.output_tokens', 'reasoning_tokens'],
        ['error.type', 'error'],
        ['trogonai.stream.failure_reason', 'reason'],
        ['trogonai.relay.invocation', 'ledger'],
      ]) {
        if (fields[key] !== undefined) parts.push(title + '=' + fields[key]);
      }
      lines.push('  ' + parts.join('  '));
    }
  }
  return lines.join('\n');
}

if (import.meta.main) {
  try {
    console.log(report('/traces', process.argv.slice(2)));
  } catch {
    console.error('Usage: mise run provider-demo:traces -- [--json] [--metrics | [--logs] [trace-id-or-prefix]]');
    process.exitCode = 1;
  }
}
