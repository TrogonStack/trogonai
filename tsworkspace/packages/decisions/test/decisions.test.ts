import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { createHash, generateKeyPairSync, randomBytes, randomUUID, sign } from 'node:crypto';
import { once } from 'node:events';
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { createServer, type IncomingMessage, type ServerResponse } from 'node:http';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { text } from 'node:stream/consumers';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';

import { createDecision, verifyDecision, type DecisionEvidence } from '../src/index.ts';

const keys = generateKeyPairSync('ed25519');
const publicKey = keys.publicKey.export({ format: 'jwk' }).x!;
const connectionSha256 = randomBytes(32).toString('hex');
const bearer = randomBytes(32).toString('base64url');
const request = { model: 'gpt-4o-mini', stream: true, input: 'Rückerstattung?' } as const;
const output = '{"decision":"approve"}';

function sha256(value: string) {
  return createHash('sha256').update(value).digest('hex');
}

function fixture(overrides = {}, body = JSON.stringify(request)): DecisionEvidence {
  const statement = JSON.stringify({
    type: 'trogonai.decision.gateway.v1',
    tenant: 'test',
    person: 'test-user',
    requestId: randomUUID(),
    connectionSha256,
    provider: 'openai',
    model: request.model,
    responseModel: 'gpt-4o-mini-2024-07-18',
    responseId: 'resp_example',
    issuedAt: 1_800_000_000,
    requestSha256: sha256(body),
    outputSha256: sha256(output),
    ...overrides,
  });
  return {
    bundle: { request: body, output },
    receipt: { statement, signature: sign(null, Buffer.from(statement), keys.privateKey).toString('base64url') },
  };
}

test('offline verification checks both exact UTF-8 payloads and an independently trusted key', () => {
  const original = fixture();
  const statement = verifyDecision(JSON.parse(JSON.stringify(original)), publicKey);
  assert.equal(statement.responseId, 'resp_example');
  assert.equal(statement.connectionSha256, connectionSha256);
  const other = generateKeyPairSync('ed25519').publicKey.export({ format: 'jwk' }).x!;
  assert.throws(() => verifyDecision(original, other), /signature/);
  assert.throws(() => verifyDecision(original, publicKey + '='), /encoding/);
  for (const field of ['request', 'output'] as const) {
    const altered = structuredClone(original);
    altered.bundle[field] += ' ';
    assert.throws(() => verifyDecision(altered, publicKey), /digest/);
  }
  original.receipt.statement += ' ';
  assert.throws(() => verifyDecision(original, publicKey), /signature/);
});

test('rejects extra fields, unsupported statement kinds, inconsistent models and noncanonical encodings', () => {
  const evidence = fixture();
  for (const invalid of [
    { ...evidence, approval: true },
    { ...evidence, bundle: { ...evidence.bundle, approval: true } },
    { ...evidence, receipt: { ...evidence.receipt, publicKey } },
    fixture({ approval: true }),
    fixture({ type: 'other' }),
    fixture({ model: 'gpt-4o' }),
    fixture({ issuedAt: -1 }),
    fixture({ responseModel: 'not a model' }),
    fixture({ requestSha256: 'unknown' }),
    fixture({}, JSON.stringify({ ...request, stream: false })),
  ]) {
    assert.throws(() => verifyDecision(invalid, publicKey));
  }
  evidence.receipt.signature += '=';
  assert.throws(() => verifyDecision(evidence, publicKey), /encoding/);
});

async function callGateway(handler: (req: IncomingMessage, res: ServerResponse) => void) {
  const server = createServer(handler);
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
  try {
    const address = server.address();
    assert.ok(address && typeof address !== 'string');
    return await createDecision({ port: address.port, bearer, connectionSha256, publicKey }, request);
  } finally {
    server.close();
  }
}

test('gateway request opts in and returns only verified, portable evidence', async () => {
  const result = await callGateway(async (req, res) => {
    assert.equal(req.method, 'POST');
    assert.equal(req.url, '/v1/responses');
    assert.equal(req.headers['x-trogonai-decision-receipt'], 'v1');
    assert.equal(req.headers['x-trogonai-connection-sha256'], connectionSha256);
    assert.equal(req.headers['content-type'], 'application/json');
    assert.equal(req.headers.accept, 'text/event-stream');
    assert.ok(req.headers.authorization === `Bearer ${bearer}`);
    assert.equal(req.headers['sec-fetch-mode'], undefined);
    const requestId = req.headers['idempotency-key'];
    assert.match(String(requestId), /^[0-9a-f]{8}-[0-9a-f]{4}-4/);
    const body = await text(req);
    assert.equal(body, JSON.stringify(request));
    res.writeHead(200, { 'content-type': 'application/json' });
    res.end(JSON.stringify(fixture({ requestId }, body)));
  });
  assert.equal(result.bundle.output, output);
  assert.ok(!JSON.stringify(result).includes(bearer));
  verifyDecision(result, publicKey);
});

test('rejects valid receipts for a different request, connection or invocation and unsigned replies', async () => {
  for (const reply of [
    (requestId: unknown) => fixture({ requestId }, JSON.stringify({ ...request, input: 'different' })),
    (requestId: unknown) => fixture({ requestId, connectionSha256: '0'.repeat(64) }),
    () => fixture(),
    (requestId: unknown) => ({ ...fixture({ requestId }), receipt: {} }),
  ]) {
    await assert.rejects(
      callGateway((req, res) => {
        res.writeHead(200, { 'content-type': 'application/json' });
        res.end(JSON.stringify(reply(req.headers['idempotency-key'])));
      }),
      /invocation|evidence/,
    );
  }
});

test('fails closed on redirects and ordinary event streams', async () => {
  for (const status of [307, 200]) {
    await assert.rejects(
      callGateway((_req, res) => {
        res.writeHead(status, { location: '/', 'content-type': 'text/event-stream' });
        res.end();
      }),
      /gateway/,
    );
  }
});

test('offline CLI reports success and failure without disclosing application data', (t) => {
  const dir = mkdtempSync(join(tmpdir(), 'decisions-'));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  const file = join(dir, 'evidence.json');
  const cli = fileURLToPath(new URL('../src/cli.ts', import.meta.url));
  const evidence = fixture();
  for (const expected of [0, 1]) {
    writeFileSync(file, JSON.stringify(evidence));
    const result = spawnSync(process.execPath, [cli, 'verify', file, publicKey], { encoding: 'utf8' });
    assert.equal(result.status, expected, result.stderr);
    assert.match(result.stdout + result.stderr, expected ? /failed/ : /verified/);
    assert.doesNotMatch(result.stdout + result.stderr, /Rückerstattung|approve|reject/);
    evidence.bundle.output = 'reject';
  }
});
