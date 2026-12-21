import { z } from 'zod';

const agent = z.enum(['worker-a', 'worker-b', 'worker-c']);
const revision = z
  .string()
  .regex(/^(?:0|[1-9]\d{0,19})$/)
  .refine((value) => value.length < 20 || value <= '18446744073709551615');
const access = z.enum(['off', 'models', 'responses', 'both']);
const model = z.string().regex(/^[!-~]{1,256}$/);

export const workerRequest = z.strictObject({
  slot: z.enum(['personal', 'work']),
  connectionId: z.string().regex(/^[A-Za-z0-9_-]{43}$/),
});

function matchesScope(fields: { access: string; model?: string }) {
  return (fields.access === 'responses' || fields.access === 'both') === (fields.model !== undefined);
}

const assignment = z.strictObject({ agent, revision, access, model: model.optional() });
export const workerChange = workerRequest.extend(assignment.shape).refine(matchesScope);
const worker = assignment
  .extend({ access: access.or(z.literal('elsewhere')) })
  .refine(matchesScope)
  .refine((row) => row.access !== 'elsewhere' || row.revision === '0');
const outcome = z.enum([
  'completed',
  'incomplete',
  'quota',
  'usage_limit',
  'rate_limited',
  'unauthorized',
  'payment_required',
  'provider_error',
  'cancelled',
  'interrupted',
  'rejected',
  'invalid',
  'duplicate',
  'unavailable',
  'denied',
]);
const activity = z
  .strictObject({
    agent,
    decision: z.enum(['allow', 'deny']),
    operation: z.enum(['models', 'responses']),
    occurredAt: z.iso.datetime(),
    trace: z
      .string()
      .regex(/^[0-9a-f]{16}$/)
      .optional(),
    outcome: outcome.optional(),
    inputTokens: z.int().nonnegative().optional(),
    outputTokens: z.int().nonnegative().optional(),
  })
  .refine((row) => {
    const usage = row.inputTokens !== undefined || row.outputTokens !== undefined;
    if (row.decision === 'deny') return !usage && row.outcome === undefined;
    return !usage || row.operation === 'responses';
  });

export const workerPage = z.strictObject({
  workers: z
    .array(worker)
    .length(agent.options.length)
    .refine((workers) => new Set(workers.map((item) => item.agent)).size === workers.length),
  activity: z.array(activity).max(25).nullable(),
});

export type WorkerAccess = z.infer<typeof worker>;
export type WorkerActivity = z.infer<typeof activity>;
export type WorkerPage = z.infer<typeof workerPage>;
export type WorkerChange = z.infer<typeof workerChange>;

function post(
  action: 'workers' | 'worker-access',
  fields: Record<string, string | undefined>,
  signal: AbortSignal,
  request: typeof fetch,
) {
  const body = new URLSearchParams();
  for (const [key, value] of Object.entries(fields)) {
    if (value !== undefined) body.set(key, value);
  }
  return request('/auth/chatgpt/' + action, {
    method: 'POST',
    body,
    credentials: 'same-origin',
    cache: 'no-store',
    redirect: 'error',
    signal: AbortSignal.any([signal, AbortSignal.timeout(15_000)]),
  });
}

export async function readWorkers(
  account: z.infer<typeof workerRequest>,
  signal: AbortSignal,
  request: typeof fetch = fetch,
): Promise<WorkerPage | 'access-changed'> {
  const response = await post('workers', workerRequest.parse(account), signal, request);
  if (response.status === 403 || response.status === 409) return 'access-changed';
  if (response.status !== 200) throw new Error('Worker access unavailable');
  return workerPage.parse(await response.json());
}

export async function saveWorker(
  change: WorkerChange,
  signal: AbortSignal,
  request: typeof fetch = fetch,
): Promise<'saved' | 'stale' | 'access-changed'> {
  const response = await post('worker-access', workerChange.parse(change), signal, request);
  if (response.status === 403 || response.status === 409) return 'access-changed';
  if (response.status === 412) return 'stale';
  if (response.status !== 204) throw new Error('Could not update worker access');
  return 'saved';
}
