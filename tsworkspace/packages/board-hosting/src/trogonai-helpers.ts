import { type BoardBinding, HttpError, type Protocol } from '@vercel/board';
import { z } from 'zod';

type HelperMethod = 'typing' | 'synced' | 'linked';
type Identity = { principal: string; actor: string };
type NativeRequest = (path: string, body?: Record<string, unknown>) => Promise<unknown>;

const identifier = z.string().min(1).max(400);
const identity = z.object({ principal: identifier, actor: identifier, owner: identifier });
const copy = z.object({ thread: identifier, message: identifier, files: z.array(z.string()).nullable().optional() });
const threadProof = identity.extend({
  message: identifier,
  thread: identifier,
  channel: identifier,
  targets: z.array(identifier),
  external: z.record(z.string(), identifier),
  copies: z.record(z.string(), copy),
  undelivered: z.record(z.string(), z.string()),
});
const linkedProof = identity.extend({ key: identifier, thread: identifier, message: identifier });
const message = z.looseObject({
  id: identifier,
  thread: identifier,
  channel: identifier,
  deleted: z.boolean(),
  origin: z.looseObject({ thread: identifier, message: identifier }).nullable(),
});
const threadView = z.looseObject({ message, replies: z.array(message), cursor: z.string() });
const locations = z.array(z.object({ platform: z.string(), thread: identifier, message: identifier.nullable() }));
const typingInput = z.object({ id: identifier, status: z.string().optional() });
const linkedInput = z.object({ url: z.string().url().max(4000) });
const typingOutput = z.object({ targets: z.array(identifier) });
const syncedOutput = z.object({
  targets: z.array(
    z.object({
      target: identifier,
      key: identifier,
      thread: identifier.nullable(),
      message: identifier.nullable(),
      url: z.string().nullable(),
      undelivered: z.string().nullable(),
    }),
  ),
});

function invalid() {
  return new HttpError(502, 'invalid_gateway_response', 'Board returned an invalid helper proof');
}
function missing() {
  return new HttpError(404, 'message_not_found', 'No readable Board message for that link');
}

function checkIdentity(proof: Identity & { owner: string }, caller: Identity, owner: string) {
  if (proof.principal !== caller.principal || proof.actor !== caller.actor || proof.owner !== owner)
    throw new HttpError(
      403,
      'gateway_identity_mismatch',
      'Board helper access does not belong to this caller and connector',
    );
}

export async function callHelper<M extends HelperMethod>(
  binding: BoardBinding,
  method: M,
  input: Protocol[M]['input'],
  caller: Identity,
  owner: string,
  request: NativeRequest,
  signal: AbortSignal,
): Promise<Protocol[M]['output']> {
  if (method === 'linked') {
    const parsed = linkedInput.safeParse(input);
    if (!parsed.success) throw new HttpError(400, 'invalid_request', 'Invalid external link');
    const located = locations.safeParse(binding.locate(parsed.data.url));
    if (!located.success)
      throw new HttpError(502, 'invalid_provider_response', 'The connector returned invalid locations');
    const candidates = located.data.flatMap((location) =>
      binding.sync
        .filter(({ platform }) => platform === location.platform)
        .map((entry) => ({ key: entry.key, thread: `${entry.key}:${location.thread}`, message: location.message })),
    );
    if (candidates.length === 0) throw missing();
    const found = linkedProof.safeParse(await request('/helpers/linked', { locations: candidates }));
    signal.throwIfAborted();
    if (!found.success) throw invalid();
    checkIdentity(found.data, caller, owner);
    if (!candidates.some(({ key }) => key === found.data.key)) throw invalid();
    const result = threadView.safeParse(await request(`/messages/${encodeURIComponent(found.data.message)}`));
    signal.throwIfAborted();
    if (
      !result.success ||
      result.data.message.id !== found.data.thread ||
      ![result.data.message, ...result.data.replies].some(({ id }) => id === found.data.message)
    )
      throw invalid();
    return result.data as Protocol[M]['output'];
  }
  const parsed = typingInput.safeParse(input);
  if (!parsed.success) throw new HttpError(400, 'invalid_request', 'Invalid message helper parameters');
  const checked = threadProof.safeParse(
    await request('/helpers/thread', { id: parsed.data.id, action: method === 'typing' ? 'typing' : 'read' }),
  );
  signal.throwIfAborted();
  if (!checked.success) throw invalid();
  checkIdentity(checked.data, caller, owner);
  const proof = checked.data;
  if (proof.message !== parsed.data.id) throw invalid();
  if (method === 'typing') {
    if (proof.targets.length === 0) return { targets: [] } as Protocol[M]['output'];
    const view = threadView.safeParse(await request(`/messages/${encodeURIComponent(proof.thread)}`));
    signal.throwIfAborted();
    if (!view.success || view.data.message.id !== proof.thread || view.data.message.channel !== proof.channel)
      throw invalid();
    const messages = [view.data.message, ...view.data.replies] as Protocol['message']['output']['message'][];
    const result = typingOutput.safeParse({ targets: await binding.typing(messages, parsed.data.status) });
    signal.throwIfAborted();
    if (!result.success || result.data.targets.some((target) => !Object.values(proof.external).includes(target)))
      throw new HttpError(502, 'invalid_provider_response', 'The connector returned invalid typing targets');
    return result.data as Protocol[M]['output'];
  }
  const result = syncedOutput.safeParse({
    targets: await Promise.all(
      proof.targets.map(async (target) => {
        const key = target.slice(0, target.indexOf(':'));
        const external = proof.external[target] ?? null;
        const delivered = proof.copies[target] ?? (external === null ? undefined : proof.copies[external]);
        return {
          target,
          key,
          thread: delivered?.thread ?? external,
          message: delivered?.message ?? null,
          url: delivered ? await binding.linkOf(key, delivered.thread, delivered.message) : null,
          undelivered: proof.undelivered[target] ?? null,
        };
      }),
    ),
  });
  signal.throwIfAborted();
  if (!result.success)
    throw new HttpError(502, 'invalid_provider_response', 'The connector returned invalid sync status');
  return result.data as Protocol[M]['output'];
}
