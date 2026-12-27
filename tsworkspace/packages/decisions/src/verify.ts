import { createHash, createPublicKey, verify, type KeyObject } from 'node:crypto';

import { z } from 'zod';

const text = z
  .string()
  .min(1)
  .refine((value) => value.isWellFormed());
const responseToken = z.string().regex(/^[!-~]{1,256}$/);
export const digest = z.string().regex(/^[0-9a-f]{64}$/);

const envelope = z.strictObject({
  bundle: z.strictObject({ request: text, output: text }),
  receipt: z.strictObject({ statement: text, signature: text }),
});

const statement = z.strictObject({
  type: z.literal('trogonai.decision.gateway.v1'),
  tenant: text,
  person: text,
  requestId: z.guid().refine((id) => id === id.toLowerCase() && !/^[0-]+$/.test(id)),
  connectionSha256: digest,
  provider: z.literal('openai'),
  model: text,
  responseModel: responseToken,
  responseId: responseToken,
  issuedAt: z.int().nonnegative(),
  requestSha256: digest,
  outputSha256: digest,
});

export type DecisionEvidence = z.infer<typeof envelope>;
export type DecisionStatement = z.infer<typeof statement>;

function decode(value: string, length: number): Buffer {
  const bytes = Buffer.from(value, 'base64url');
  if (bytes.length !== length || bytes.toString('base64url') !== value) {
    throw new Error('Invalid decision receipt encoding');
  }
  return bytes;
}

export function trustedKey(publicKey: string): KeyObject {
  decode(publicKey, 32);
  return createPublicKey({ key: { kty: 'OKP', crv: 'Ed25519', x: publicKey }, format: 'jwk' });
}

function sha256(value: string): string {
  return createHash('sha256').update(value, 'utf8').digest('hex');
}

function parseJson(value: string): unknown {
  try {
    return JSON.parse(value);
  } catch {
    throw new Error('Invalid decision JSON');
  }
}

export function authenticate(value: unknown, key: KeyObject) {
  const parsed = envelope.safeParse(value);
  if (!parsed.success) throw new Error('Invalid decision evidence');
  const { bundle, receipt } = parsed.data;
  if (!verify(null, Buffer.from(receipt.statement, 'utf8'), key, decode(receipt.signature, 64))) {
    throw new Error('Invalid decision signature');
  }

  const claims = statement.safeParse(parseJson(receipt.statement));
  if (!claims.success) throw new Error('Invalid decision statement');
  const { requestSha256, outputSha256, model } = claims.data;
  if (sha256(bundle.request) !== requestSha256 || sha256(bundle.output) !== outputSha256) {
    throw new Error('Decision evidence digest mismatch');
  }
  const request = z.object({ model: z.literal(model), stream: z.literal(true) });
  if (!request.safeParse(parseJson(bundle.request)).success) throw new Error('Invalid witnessed request');
  return { evidence: parsed.data, statement: claims.data };
}

/** Throws if the signed statement or either evidence digest fails verification. */
export function verifyDecision(evidence: unknown, publicKey: string): DecisionStatement {
  return authenticate(evidence, trustedKey(publicKey)).statement;
}
