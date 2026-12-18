import { randomUUID } from 'node:crypto';
import { request } from 'node:http';
import { addAbortSignal } from 'node:stream';
import { pipeline } from 'node:stream/promises';

import { identity } from './identity.mjs';

const maxRequestBytes = 256 * 1024;
const maxResponseBytes = 8 * 1024 * 1024;
const uuid = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/;

class GatewayError extends Error {}

async function readBody(input, signal) {
  const chunks = [];
  let size = 0;
  for await (const chunk of addAbortSignal(signal, input)) {
    size += chunk.length;
    if (size > maxRequestBytes) break;
    chunks.push(chunk);
  }
  if (!size || size > maxRequestBytes) throw new GatewayError('Invalid request or idempotency key.');
  return Buffer.concat(chunks, size);
}

async function* bounded(source) {
  let remaining = maxResponseBytes;
  for await (const chunk of source) {
    remaining -= chunk.length;
    if (remaining < 0) throw new GatewayError('Response exceeded the relay limit.');
    yield chunk;
  }
}

export async function streamResponses({
  input,
  output,
  key = randomUUID(),
  identify = identity,
  onCodexTrace,
  socketPath = '/run/trogonai-services/gateway.sock',
  signal = AbortSignal.timeout(90_000),
}) {
  if (!uuid.test(key) || key === '00000000-0000-0000-0000-000000000000')
    throw new GatewayError('Invalid request or idempotency key.');

  try {
    const body = await readBody(input, signal);
    const headers = {
      'Content-Type': 'application/json',
      Accept: 'text/event-stream',
      'Idempotency-Key': key,
      Authorization: 'Bearer ' + (await identify()),
      ...(onCodexTrace && { 'x-trogonai-client': 'codex' }),
    };
    const response = await new Promise((resolve, reject) => {
      const req = request(
        { socketPath, method: 'POST', path: '/v1/responses', headers, agent: false, signal },
        resolve,
      );
      req.on('error', reject);
      req.end(body);
    });
    const traces = response.headersDistinct['x-trogonai-trace'];
    if (onCodexTrace && traces?.length === 1 && /^[a-f0-9]{32}$/.test(traces[0]) && !/^0+$/.test(traces[0])) {
      onCodexTrace(traces[0].slice(0, 16));
    }
    if (response.statusCode !== 200) {
      response.destroy();
      throw new GatewayError('Gateway returned HTTP ' + response.statusCode + '.');
    }
    if (response.headers['content-type']?.split(';')[0].trim().toLowerCase() !== 'text/event-stream') {
      response.destroy();
      throw new GatewayError('Expected an event stream.');
    }
    await pipeline(response, bounded, output, { signal });
  } catch (error) {
    if (error instanceof GatewayError) throw error;
    throw new GatewayError('Gateway stream interrupted.');
  }
}

if (import.meta.main) {
  try {
    await streamResponses({
      input: process.stdin,
      output: process.stdout,
      key: process.argv[2],
      onCodexTrace:
        process.argv[3] === '--codex' ? (prefix) => console.error('Gateway trace ' + prefix + '.') : undefined,
    });
  } catch (error) {
    console.error(error instanceof GatewayError ? error.message : 'Unable to stream the response.');
    process.exitCode = 1;
  }
}
