import { randomUUID } from 'node:crypto';
import { request as post, type IncomingMessage } from 'node:http';

import { authenticate, digest, trustedKey, type DecisionEvidence } from './verify.ts';

export { verifyDecision, type DecisionEvidence, type DecisionStatement } from './verify.ts';

// Allows JSON escaping of the gateway's 256 KiB request and 2 MiB response.
const maxEvidenceBytes = 8 * 1024 * 1024;

export interface DecisionGateway {
  port: number;
  bearer: string;
  connectionSha256: string;
  publicKey: string;
}

export interface DecisionRequest {
  model: string;
  input: string | readonly unknown[];
  stream: true;
  [option: string]: unknown;
}

async function readEvidence(response: IncomingMessage): Promise<unknown> {
  if (response.statusCode !== 200 || response.headers['content-type']?.split(';')[0] !== 'application/json') {
    response.destroy();
    throw new Error('Decision gateway did not return evidence');
  }
  const chunks: Buffer[] = [];
  let size = 0;
  for await (const chunk of response) {
    size += chunk.length;
    if (size > maxEvidenceBytes) throw new Error('Decision evidence exceeds size limit');
    chunks.push(chunk);
  }
  try {
    return JSON.parse(new TextDecoder('utf-8', { fatal: true }).decode(Buffer.concat(chunks)));
  } catch {
    throw new Error('Invalid decision evidence');
  }
}

/** Returns a JSON-serializable bundle and receipt only after verifying the response against this invocation. */
export async function createDecision(
  { port, bearer, connectionSha256, publicKey }: DecisionGateway,
  request: DecisionRequest,
): Promise<DecisionEvidence> {
  if (!Number.isInteger(port) || port < 1 || port > 65535 || !digest.safeParse(connectionSha256).success) {
    throw new Error('Invalid decision gateway configuration');
  }
  const key = trustedKey(publicKey);
  const requestId = randomUUID();
  const body = JSON.stringify(request);
  // The native gateway rejects browser sec-fetch-* headers, including those added by fetch.
  const response = await new Promise<IncomingMessage>((resolve, reject) => {
    const outgoing = post(
      {
        hostname: '127.0.0.1',
        port,
        agent: false,
        method: 'POST',
        path: '/v1/responses',
        signal: AbortSignal.timeout(70_000),
        headers: {
          authorization: `Bearer ${bearer}`,
          'content-type': 'application/json',
          accept: 'text/event-stream',
          'idempotency-key': requestId,
          'x-trogonai-connection-sha256': connectionSha256,
          'x-trogonai-decision-receipt': 'v1',
        },
      },
      resolve,
    );
    outgoing.on('error', reject);
    outgoing.end(body);
  });
  const { evidence, statement } = authenticate(await readEvidence(response), key);
  if (
    statement.requestId !== requestId ||
    statement.connectionSha256 !== connectionSha256 ||
    evidence.bundle.request !== body
  ) {
    throw new Error('Receipt does not match this invocation');
  }
  return evidence;
}
