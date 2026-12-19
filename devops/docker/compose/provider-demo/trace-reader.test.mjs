import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { randomUUID } from 'node:crypto';
import { mkdtempSync, rmSync, symlinkSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';

import { report } from './trace-reader.mjs';

const marker = 'fixture-discard-private-field';
const label = (key, stringValue) => ({ key, value: { stringValue } });
const integer = (key, intValue) => ({ key, value: { intValue } });
const traceId = 'a'.repeat(32);
const inference = {
  traceId,
  spanId: 'b'.repeat(16),
  parentSpanId: 'c'.repeat(16),
  name: 'generate response',
  startTimeUnixNano: '1700000000000000000',
  endTimeUnixNano: '1700000000165000000',
  traceState: 'testing=' + marker,
  events: [{ name: marker, timeUnixNano: '1700000000000000001' }],
  status: { code: 2, message: marker },
  attributes: [
    label('trogonai.caller', 'worker'),
    label('trogonai.stream.outcome', 'quota'),
    label('trogonai.stream.failure_reason', marker),
    label('trogonai.relay.invocation', 'f'.repeat(16)),
    integer('http.response.status_code', '200'),
    integer('gen_ai.usage.input_tokens', 7),
    integer('gen_ai.usage.output_tokens', '0'),
    label('error.type', 'quota'),
    label('gen_ai.request.model', marker),
    label('prompt', marker),
  ],
};

function batch(spans, service = 'trogonai-llm-gateway') {
  const resource = {
    attributes: [label('service.name', service), label('private', marker), label('service.name', marker)],
    entityRefs: [{ schemaUrl: marker, type: marker, idKeys: [marker], descriptionKeys: [marker] }],
  };
  const scope = { name: marker, version: marker, attributes: [label('private', marker)] };
  return JSON.stringify({
    resourceSpans: [{ resource, schemaUrl: marker, scopeSpans: [{ scope, spans, schemaUrl: marker }] }],
  });
}

function directory(t) {
  const dir = mkdtempSync(join(tmpdir(), 'trace-reader-'));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  return dir;
}

test('the reader accepts only fixed labels, valid IDs, HTTP status and bounded usage', (t) => {
  const dir = directory(t);
  const invalid = [
    label('gen_ai.usage.input_tokens', marker),
    integer('gen_ai.usage.output_tokens', '-5'),
    integer('http.response.status_code', '999'),
    label('trogonai.relay.invocation', marker),
    label('trogonai.stream.output_kind', marker),
    label('trogonai.caller', marker),
    label('error.type', marker),
  ];
  const data = [
    batch([inference], marker),
    batch([
      { ...inference, traceId: marker },
      { ...inference, name: marker },
      { ...inference, attributes: invalid },
    ]),
  ];
  writeFileSync(join(dir, 'spans.jsonl'), data.join('\n'));
  const output = report(dir, ['--json']);
  assert.ok(!output.includes(marker));
  const spans = JSON.parse(output);
  assert.equal(spans.length, 1);
  assert.deepEqual(spans[0].attributes, {});
  assert.throws(() => report(dir, ['--json', '../data']));
  assert.throws(() => report(dir, ['--json', traceId, 'extra']));
});

test('rotated batches join the selected trace, skipping symlinks and a partial last line', (t) => {
  const dir = directory(t);
  assert.equal(report(dir, ['--json']), '[]');
  writeFileSync(join(dir, 'spans-2026-10-29T11-12-13.456-size.jsonl'), batch([inference]));
  writeFileSync(join(dir, 'unrelated'), batch([inference]));
  symlinkSync('unrelated', join(dir, 'spans-2026-10-29T11-12-13.555-size.jsonl'));
  const grant = { ...inference, name: 'check grant', spanId: inference.parentSpanId, parentSpanId: '', attributes: [] };
  writeFileSync(
    join(dir, 'spans.jsonl'),
    batch([grant, { ...grant, traceId: 'd'.repeat(32) }]) + '\n{"resourceSpans":',
  );
  const selected = JSON.parse(report(dir, ['--json', traceId]));
  assert.equal(selected.length, 2);
  assert.equal(selected[0].parentSpanId, selected[1].spanId);
  const display = report(dir, [traceId]);
  assert.ok(!display.includes(marker));
  assert.match(display, /check grant/);
  assert.match(display, /165ms.*caller=worker.*HTTP=200.*outcome=quota.*input_tokens=7.*output_tokens=0.*ledger=f{16}/);
});

const requestTime = inference.startTimeUnixNano;
const model = 'gpt-6.3-astra';
const outcomeKey = 'trogonai.stream.outcome';
const sample = {
  ...inference,
  name: 'chat ' + model,
  kind: 3,
  attributes: [
    label('gen_ai.provider.name', 'openai'),
    label('gen_ai.operation.name', 'chat'),
    label('openai.api.type', 'responses'),
    label('gen_ai.request.model', model),
    label('gen_ai.response.model', 'gpt-4.1-2025-04-14'),
    label('trogonai.client.name', 'codex'),
    label('http.request.method', 'POST'),
    label('http.route', '/v1/responses'),
    label('url.scheme', 'http'),
    label('network.protocol.version', '1.1'),
    label('error.type', '502'),
    { key: 'gen_ai.request.stream', value: { boolValue: true } },
    { key: 'gen_ai.response.time_to_first_chunk', value: { doubleValue: 0.03 } },
    integer('gen_ai.usage.cache_read.input_tokens', '7552'),
    integer('gen_ai.usage.reasoning.output_tokens', '32'),
    label('trogonai.relay.invocation', 'f'.repeat(16)),
    label(outcomeKey, 'completed'),
    label('api.key', marker),
    label('gen_ai.input.messages', marker),
    label('gen_ai.output.messages', marker),
  ],
};
const histogramName = 'gen_ai.client.inference.duration';
const counterName = 'gen_ai.client.inference.usage.input_tokens';
const point = {
  timeUnixNano: requestTime,
  attributes: sample.attributes,
  exemplars: [{ timeUnixNano: requestTime, asDouble: 0.7, filteredAttributes: [label('private', marker)] }],
};
const histogram = {
  name: histogramName,
  unit: 's',
  description: marker,
  metadata: [label('private', marker)],
  histogram: { aggregationTemporality: 2, dataPoints: [{ ...point, count: '2', sum: 1.4, bucketCounts: ['2'] }] },
};
const counter = {
  name: counterName,
  unit: '{token}',
  description: marker,
  metadata: [label('private', marker)],
  sum: { aggregationTemporality: 2, isMonotonic: true, dataPoints: [{ ...point, asInt: '12083' }] },
};
const log = {
  traceId,
  spanId: inference.spanId,
  body: { stringValue: 'gateway request finished' },
  severityText: marker,
  eventName: marker,
  observedTimeUnixNano: requestTime,
  attributes: sample.attributes,
};

function signals() {
  const {
    resourceSpans: [
      {
        resource,
        scopeSpans: [{ scope }],
      },
    ],
  } = JSON.parse(batch([]));
  const group = { resource, schemaUrl: marker };
  const secret = { scope, schemaUrl: marker };
  const metrics = [
    histogram,
    counter,
    { ...histogram, histogram: { aggregationTemporality: 2, dataPoints: [] } },
    { ...histogram, name: marker },
    { ...counter, unit: marker },
    { ...counter, sum: { ...counter.sum, isMonotonic: false } },
    { ...counter, sum: { ...counter.sum, aggregationTemporality: 1, dataPoints: [{ ...point, asInt: '999' }] } },
    { ...histogram, name: counterName },
  ];
  const logRecords = [
    log,
    { ...log, body: { stringValue: marker } },
    { ...log, body: { kvlistValue: { values: [label('private', marker)] } } },
    { ...log, attributes: [label(outcomeKey, marker)] },
  ];
  return {
    logs: JSON.stringify({ resourceLogs: [{ ...group, scopeLogs: [{ ...secret, logRecords }] }] }),
    metrics: JSON.stringify({ resourceMetrics: [{ ...group, scopeMetrics: [{ ...secret, metrics }] }] }),
  };
}

function verifySignals(metrics, logs) {
  const duration = metrics.find((m) => m.name === histogramName);
  assert.equal(metrics.length, 2);
  assert.equal(duration.count, 2);
  assert.equal(duration.sum, 1.4);
  assert.equal(duration.attributes['gen_ai.request.model'], model);
  assert.equal(duration.attributes['trogonai.relay.invocation'], undefined);
  assert.equal(metrics.find((m) => m.name === counterName).value, 12083);
  assert.equal(logs.length, 1);
  assert.equal(logs[0].traceId, traceId);
  assert.equal(logs[0].spanId, inference.spanId);
  assert.equal(logs[0].body, 'gateway request finished');
  assert.deepEqual(logs[0].attributes, { [outcomeKey]: 'completed' });
  assert.ok(!JSON.stringify([metrics, logs]).includes(marker));
}

function verifySample(span) {
  assert.equal(span.kind, 'CLIENT');
  assert.equal(span.status, 'ERROR');
  assert.equal(span.attributes['gen_ai.request.model'], model);
  assert.equal(span.attributes['gen_ai.response.model'], 'gpt-4.1-2025-04-14');
  assert.equal(span.attributes['gen_ai.request.stream'], true);
  assert.equal(span.attributes['gen_ai.response.time_to_first_chunk'], 0.03);
  assert.equal(span.attributes['gen_ai.usage.cache_read.input_tokens'], 7552);
  assert.equal(span.attributes['gen_ai.usage.reasoning.output_tokens'], 32);
  assert.equal(span.attributes['trogonai.client.name'], 'codex');
  assert.equal(span.attributes['network.protocol.version'], '1.1');
  assert.equal(span.attributes['http.route'], '/v1/responses');
  assert.equal(span.attributes['http.request.method'], 'POST');
  assert.equal(span.attributes['openai.api.type'], 'responses');
  assert.equal(span.attributes['error.type'], '502');
  assert.ok(!JSON.stringify(span).includes(marker));
}

test('reader permits exact model names, numeric HTTP errors and safe stream measurements only', (t) => {
  const dir = directory(t);
  const invalid = {
    ...sample,
    name: 'POST /v1/responses',
    kind: 2,
    status: {},
    attributes: [
      label('gen_ai.request.model', model + '-' + marker),
      label('gen_ai.response.model', 'gpt-6x3-astra'),
      label('http.route', '/v1/responses?' + marker),
      label('error.type', '399'),
      label('gen_ai.request.stream', 'true'),
      { key: 'gen_ai.response.time_to_first_chunk', value: { doubleValue: -1 } },
      integer('gen_ai.usage.reasoning.output_tokens', '9007199254740992'),
    ],
  };
  writeFileSync(join(dir, 'spans.jsonl'), batch([sample, { ...sample, name: 'chat ' + marker }, invalid]));
  const spans = JSON.parse(report(dir, ['--json', traceId.slice(0, 16)]));
  assert.equal(spans.length, 2);
  verifySample(spans[0]);
  assert.equal(spans[1].kind, 'SERVER');
  assert.equal(spans[1].status, 'UNSET');
  assert.deepEqual(spans[1].attributes, {});
  assert.throws(() => report(dir, [traceId.slice(0, 15)]));
});

test('reader projects only bounded gateway diagnostics and the latest cumulative series', (t) => {
  const dir = directory(t);
  const payload = signals();
  writeFileSync(join(dir, 'logs.jsonl'), payload.logs);
  writeFileSync(join(dir, 'metrics.jsonl'), payload.metrics);
  writeFileSync(
    join(dir, 'metrics-2026-10-29T11-12-13.456-size.jsonl'),
    payload.metrics.replaceAll(requestTime, '1699999999999999999').replaceAll('12083', '19'),
  );
  verifySignals(
    JSON.parse(report(dir, ['--metrics', '--json'])),
    JSON.parse(report(dir, ['--json', '--logs', traceId.slice(0, 16)])),
  );
  assert.equal(report(dir, ['--json', '--logs', 'd'.repeat(32)]), '[]');
  assert.throws(() => report(dir, ['--metrics', traceId]));
  assert.throws(() => report(dir, ['--metrics', '--logs']));
  assert.throws(() => report(dir, ['--logs', '--logs']));
  assert.match(report(dir, ['--logs']), /gateway request finished/);
  assert.match(report(dir, ['--metrics']), /12083 tokens/);
  assert.ok(!report(dir, ['--metrics']).includes(marker));
  assert.ok(!report(dir, ['--logs']).includes(marker));
});

test('the private collector redacts before writing and the offline reader survives collector recreation', (t) => {
  const project = 'provider-otel-check-' + randomUUID().replaceAll('-', '');
  function docker(args, input) {
    return execFileSync('docker', args, { encoding: 'utf8', input, timeout: 120000, stdio: 'pipe' });
  }
  function compose(...args) {
    return docker(['compose', '-p', project, '-f', join(import.meta.dirname, 'compose.yaml'), ...args]);
  }
  const settings = JSON.parse(compose('--profile', 'diagnostics', 'config', '--format', 'json'));
  assert.equal(settings.services.traces.ports, undefined);
  assert.equal(settings.networks.telemetry.internal, true);
  assert.deepEqual(Object.keys(settings.services.traces.networks), ['telemetry']);
  const backend = settings.services.backend.environment;
  assert.equal(backend.OTEL_EXPORTER_OTLP_METRICS_ENDPOINT, 'http://traces:4318/v1/metrics');
  assert.equal(backend.OTEL_EXPORTER_OTLP_LOGS_ENDPOINT, 'http://traces:4318/v1/logs');
  const reader = settings.services['trace-reader'];
  assert.equal(reader.network_mode, 'none');
  assert.ok(reader.read_only && reader.volumes.every((mount) => mount.read_only));
  assert.deepEqual(reader.volumes.map((mount) => mount.target).sort(), ['/app/trace-reader.mjs', '/traces']);
  t.after(() => compose('down', '--volumes'));
  const start = () => compose('up', '-d', '--no-build', '--wait', 'traces');
  start();
  const payload = batch([
    inference,
    sample,
    { ...inference, name: marker },
    { ...inference, links: [{ traceId, spanId: inference.spanId, attributes: [label('private', marker)] }] },
  ]);
  docker(
    [
      'run',
      '--rm',
      '--network',
      project + '_telemetry',
      '-i',
      'node:26.15.1-bookworm-slim',
      'node',
      '--input-type=module',
    ],
    `for (let attempt = 0; ; attempt++) {
       try {
         const probe = await fetch('http://traces:4318/', { signal: AbortSignal.timeout(1000) });
         await probe.body?.cancel();
         break;
       } catch (error) {
         if (attempt >= 20) throw error;
         await new Promise((ready) => setTimeout(ready, 250));
       }
     }
     for (const [signal, body] of Object.entries(${JSON.stringify({ traces: payload, ...signals() })})) {
       const reply = await fetch('http://traces:4318/v1/' + signal, {
         method: 'POST', headers: { 'Content-Type': 'application/json' }, body,
       });
       if (!reply.ok) throw new Error('Collector refused the ' + signal + ' fixture');
     }`,
  );
  const read = (...args) => JSON.parse(compose('run', '--rm', '--no-deps', '-T', 'trace-reader', '--json', ...args));
  const before = read();
  assert.equal(before.length, 2);
  verifySample(before.find((s) => s.name === sample.name));
  verifySignals(read('--metrics'), read('--logs', traceId));
  const previous = before.find((s) => s.name === inference.name);
  assert.equal(previous.attributes['trogonai.stream.outcome'], 'quota');
  assert.equal(previous.attributes['gen_ai.usage.output_tokens'], 0);
  compose(
    'run',
    '--rm',
    '--no-deps',
    '-T',
    '--entrypoint',
    'node',
    'trace-reader',
    '--input-type=module',
    '-e',
    `import fs from 'node:fs'; for (const file of ['spans','metrics','logs']) if (fs.readFileSync('/traces/'+file+'.jsonl', 'utf8').includes('${marker}')) throw new Error('Privacy violation in '+file)`,
  );
  compose('down');
  assert.deepEqual(read(), before);
  verifySignals(read('--metrics'), read('--logs', traceId));
  start();
  assert.deepEqual(read(), before);
});
