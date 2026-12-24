import { type BoardBinding, HttpError, type Protocol } from '@vercel/board';
import { z } from 'zod';

type SourceMethod = 'readSource' | 'joinSource';
type Identity = { principal: string; actor: string };

const input = z.object({
  key: z.string().min(1).max(64),
  target: z.string().min(1).max(4000),
  limit: z.number().int().min(1).max(200).optional(),
  after: z.string().min(1).max(400).optional(),
});
const locations = z.array(
  z.object({ platform: z.string(), thread: z.string().min(1), message: z.string().nullable() }),
);
const proof = z.object({
  principal: z.string().min(1),
  actor: z.string().min(1),
  owner: z.string().min(1),
  key: z.string().min(1),
  source: z.string().min(1),
  channel: z.string().min(1),
  target: z.string().min(1),
  message: z.string().min(1).nullable().optional(),
});
const sourceRead = z.object({
  channel: z.string().min(1),
  name: z.string().nullable(),
  thread: z.string().nullable(),
  messages: z.array(
    z.object({
      id: z.string(),
      thread: z.string(),
      author: z.string(),
      text: z.string(),
      createdAt: z.string().nullable(),
      replies: z.number().int().nonnegative(),
      files: z.array(z.object({ name: z.string(), url: z.string().nullable() })),
    }),
  ),
  more: z.boolean(),
  next: z.string().nullable().optional(),
});
const sourceJoin = z.object({ channel: z.string().min(1), name: z.string().nullable(), joined: z.boolean() });

export async function callSource<M extends SourceMethod>(
  binding: BoardBinding,
  method: M,
  value: Protocol[M]['input'],
  identity: Identity,
  owner: string,
  authorize: (target: string, message?: string | null) => Promise<unknown>,
  signal: AbortSignal,
): Promise<Protocol[M]['output']> {
  const parsed = input.safeParse(value);
  if (!parsed.success) throw new HttpError(400, 'invalid_request', 'Invalid source parameters');
  const { key, target, limit, after } = parsed.data;
  const entry = binding.sync.find((entry) => entry.key === key);
  if (!entry) throw new HttpError(404, 'not_synced_here', 'This Board does not run the requested connector');
  let canonical = `${key}:${target}`;
  let message: string | null | undefined;
  if (URL.canParse(target)) {
    const located = locations.safeParse(binding.locate(target));
    if (!located.success)
      throw new HttpError(502, 'invalid_provider_response', 'The connector returned invalid locations');
    const candidates = new Map(
      located.data
        .filter(({ platform }) => platform === entry.platform)
        .map(({ thread, message }) => [JSON.stringify([thread, message]), { target: `${key}:${thread}`, message }]),
    );
    if (candidates.size > 1) throw new HttpError(403, 'forbidden', 'The source location is ambiguous');
    const selected = candidates.values().next().value;
    if (selected) {
      canonical = selected.target;
      message = selected.message;
    }
  }
  const checked = proof.safeParse(await authorize(canonical, message));
  signal.throwIfAborted();
  if (!checked.success)
    throw new HttpError(502, 'invalid_gateway_response', 'Board returned an invalid source access proof');
  if (
    checked.data.principal !== identity.principal ||
    checked.data.actor !== identity.actor ||
    checked.data.owner !== owner ||
    checked.data.key !== key ||
    !checked.data.source.startsWith(`${key}:`) ||
    checked.data.target !== canonical ||
    (message !== undefined && (checked.data.message ?? null) !== message)
  ) {
    throw new HttpError(
      403,
      'gateway_identity_mismatch',
      'Board source access does not belong to this caller and connector',
    );
  }
  const result =
    method === 'readSource'
      ? sourceRead.safeParse(await binding.readSource(key, target, limit ?? 50, after ?? null))
      : sourceJoin.safeParse(await binding.joinSource(key, target));
  signal.throwIfAborted();
  if (!result.success)
    throw new HttpError(502, 'invalid_provider_response', 'The connector returned an invalid source response');
  return result.data as Protocol[M]['output'];
}
