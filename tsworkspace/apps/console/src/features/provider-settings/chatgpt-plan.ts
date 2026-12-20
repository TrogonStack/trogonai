import { z } from 'zod';

import { deploymentSchema, lockedPlanSchema } from '../../plan-deployment';
import { sessionFetch } from './directory';

export type ChatGPTSlot = 'personal' | 'work';

const model = z
  .string()
  .min(1)
  .max(256)
  .regex(/^[!-~]+$/);
export const promptAuthErrors = {
  'auth-recovered': 'Access was restored. The gateway did not resend your prompt. You can send it again.',
  'auth-unavailable': 'The gateway could not verify access. Your account is still connected. Try again later.',
  'auth-rejected': 'The provider declined this request. Check the connection before sending your prompt again.',
};

const failure = z.enum([
  'reconnect',
  'auth-recovered',
  'auth-unavailable',
  'auth-rejected',
  'unavailable',
  'rejected',
  'invalid',
  'quota',
  'usage-limit',
  'rate-limit',
  'payment-required',
]);
const reason = z.enum([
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
  'no-text',
  'timeout',
  'mismatch',
]);
export type TraceReason = z.infer<typeof reason>;
const authorizationError = z.enum([
  'denied',
  'expired',
  'failed',
  'scope',
  'unavailable',
  'registration',
  'mismatch',
  'busy',
  'workspace',
  'timeout',
  'cancelled',
  'changed',
]);
const timing = {
  id: z.string().regex(/^[a-f0-9]{32}$/),
  startedAt: z.number().int().nonnegative(),
  durationMs: z.number().int().nonnegative(),
};
const modelTrace = z.strictObject({
  ...timing,
  operation: z.literal('models'),
  via: z.literal('llm-gateway').optional(),
  model: model.optional(),
  httpStatus: z.number().int().min(100).max(599).optional(),
  error: failure.or(z.literal('incomplete')).optional(),
  reason: reason.optional(),
});
const count = z.int().nonnegative().optional();
const responseTrace = modelTrace
  .extend({
    operation: z.literal('responses'),
    outputKind: z.enum(['text', 'non_text', 'empty']).optional(),
    inputTokens: count,
    outputTokens: count,
  })
  .refine((trace) => {
    if (!trace.error) return true;
    if (trace.outputKind) return false;
    return trace.error === 'incomplete' || (trace.inputTokens === undefined && trace.outputTokens === undefined);
  });
const authorizationTrace = z.strictObject({
  ...timing,
  operation: z.literal('authorization'),
  error: authorizationError,
});
const history = z
  .array(z.discriminatedUnion('operation', [modelTrace, responseTrace, authorizationTrace]))
  .max(10)
  .default([]);
export type PlanTrace = z.infer<typeof history>[number];

const status = z.discriminatedUnion('state', [
  lockedPlanSchema.extend({ deployment: deploymentSchema }),
  z.strictObject({
    state: z.literal('available'),
    deployment: deploymentSchema,
    intent: z.enum(['register', 'reconnect']).optional(),
    error: authorizationError.optional(),
    traces: history,
  }),
  z.strictObject({ state: z.literal('pending'), deployment: deploymentSchema }),
  z.strictObject({
    state: z.literal('active'),
    deployment: deploymentSchema,
    connectionId: z.string().min(1).max(256),
    requiresReconnection: z.literal(true).optional(),
    email: z.email().max(254).optional(),
    traces: history,
    models: z.array(model).max(1000).default([]),
    modelError: failure.exclude(['reconnect']).optional(),
  }),
]);
const answer = z
  .strictObject({
    trace: responseTrace.optional(),
    model,
    modelSource: z.literal('requested').optional(),
    text: z
      .string()
      .refine((value) => !!value.trim())
      .nullable(),
  })
  .refine(({ trace, text }) => {
    if (trace?.error) return false;
    return !trace?.outputKind || (trace.outputKind === 'text') === (text !== null);
  });
const rejected = z
  .discriminatedUnion('error', [
    z.strictObject({ error: failure.or(z.literal('busy')), trace: responseTrace.optional() }),
    z.strictObject({
      error: z.literal('incomplete'),
      reason: reason.optional(),
      trace: responseTrace.optional(),
    }),
  ])
  .refine(({ error, trace }) => !trace || trace.error === error);

export type PlanStatus = z.infer<typeof status>;
export type PlanAnswer = z.infer<typeof answer> | z.infer<typeof rejected>;

function post(
  action: 'status' | 'models' | 'test' | 'disconnect' | 'cancel',
  params: Record<string, string>,
  signal: AbortSignal,
) {
  return sessionFetch('/auth/chatgpt/' + action, {
    method: 'POST',
    signal:
      action === 'test'
        ? signal
        : AbortSignal.any([signal, AbortSignal.timeout(action === 'disconnect' ? 50_000 : 15_000)]),
    body: new URLSearchParams(params),
    headers: { Accept: action === 'test' ? 'text/event-stream' : 'application/json' },
  });
}

export async function readPlan(slot: ChatGPTSlot, signal: AbortSignal) {
  const response = await post('status', { slot }, signal);
  if (response.status !== 200) throw new Error('Status unavailable');
  return status.parse(await response.json());
}

export async function refreshPlanModels(slot: ChatGPTSlot, connectionId: string, signal: AbortSignal) {
  const response = await post('models', { slot, connectionId }, signal);
  if (response.status === 403 || response.status === 409) {
    const failure = rejected.parse(await response.json());
    if (failure.error === 'reconnect') return { state: 'changed' } as const;
    if (failure.error === 'busy') return { state: 'busy' } as const;
  }
  if (response.status !== 200) throw new Error('Models unavailable');
  const next = status.parse(await response.json());
  if (next.state === 'pending' || (next.state === 'active' && next.connectionId !== connectionId)) {
    return { state: 'changed' } as const;
  }
  return next;
}

export async function clearPlan(
  slot: ChatGPTSlot,
  account: Extract<PlanStatus, { state: 'active' | 'pending' }>,
  signal: AbortSignal,
) {
  const response =
    account.state === 'pending'
      ? await post('cancel', { slot }, signal)
      : await post('disconnect', { slot, connectionId: account.connectionId }, signal);
  if (response.status === 204) return 'removed';
  const failure = z.object({ error: z.string() }).safeParse(await response.json().catch(() => undefined));
  if (failure.data?.error === 'timeout') return 'removing';
  throw new Error('Could not confirm removal');
}

export async function testPlan(
  request: { slot: ChatGPTSlot; connectionId: string; model: string; prompt: string },
  signal: AbortSignal,
  onDelta: (text: string) => void,
): Promise<PlanAnswer> {
  const deadline = AbortSignal.any([signal, AbortSignal.timeout(90_000)]);
  try {
    return await readPrompt(await post('test', request, deadline), deadline, onDelta);
  } catch {
    return deadline.aborted && !signal.aborted ? { error: 'incomplete', reason: 'timeout' } : { error: 'incomplete' };
  }
}

export async function parsePlanAnswer(response: Response): Promise<PlanAnswer> {
  return (response.status === 200 ? answer : rejected).parse(await response.json());
}

const delta = z.strictObject({ text: z.string().min(1) });
// Account for the 4 MiB answer twice (deltas and final text) plus metadata.
const replyBytes = 8 * 1024 * 1024 + 16 * 1024;

async function readPrompt(
  response: Response,
  signal: AbortSignal,
  onDelta: (text: string) => void,
): Promise<PlanAnswer> {
  const streaming = response.headers.get('content-type')?.split(';')[0].trim().toLowerCase() === 'text/event-stream';
  const reader = response.body?.getReader();
  if (!reader) return { error: 'incomplete' };
  const cancel = () => void reader.cancel().catch(() => {});
  signal.addEventListener('abort', cancel, { once: true });
  const decoder = new TextDecoder('utf-8', { fatal: true });
  let remaining = replyBytes;
  let pending = '';
  const lines: string[] = [];
  let terminal: PlanAnswer | undefined;
  try {
    signal.throwIfAborted();
    if (streaming && response.status !== 200) return { error: 'incomplete' };
    while (true) {
      const { value, done } = await reader.read();
      signal.throwIfAborted();
      if (done) break;
      remaining -= value.byteLength;
      if (remaining < 0) return { error: 'incomplete', reason: 'too-large' };
      const chunk = decoder.decode(value, { stream: true });
      if (!streaming) {
        pending += chunk;
        continue;
      }
      let start = 0;
      for (let end = chunk.indexOf('\n'); end !== -1; end = chunk.indexOf('\n', start)) {
        const line = (pending + chunk.slice(start, end)).replace(/\r$/, '');
        pending = '';
        start = end + 1;
        if (terminal || line.includes('\r')) return { error: 'incomplete', reason: 'event' };
        if (line) {
          if (lines.length === 2) return { error: 'incomplete', reason: 'event' };
          lines.push(line);
          continue;
        }
        const [name, data] = lines;
        lines.length = 0;
        if (!data?.startsWith('data:')) return { error: 'incomplete', reason: 'event' };
        const payload: unknown = JSON.parse(data.slice(5));
        if (name === 'event: delta') onDelta(delta.parse(payload).text);
        else if (name === 'event: completed') terminal = answer.parse(payload);
        else if (name === 'event: error') terminal = rejected.parse(payload);
        else return { error: 'incomplete', reason: 'event' };
      }
      pending += chunk.slice(start);
    }
    pending += decoder.decode();
    if (!streaming) return (response.status === 200 ? answer : rejected).parse(JSON.parse(pending));
    if (pending || lines.length || !terminal) return { error: 'incomplete', reason: 'truncated' };
    return terminal;
  } finally {
    signal.removeEventListener('abort', cancel);
    cancel();
    reader.releaseLock();
  }
}
