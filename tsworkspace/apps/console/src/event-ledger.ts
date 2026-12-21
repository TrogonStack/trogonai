import { z } from 'zod';

const reference = z.string().regex(/^[0-9a-f]{16}$/);
const cursor = z.string().regex(/^[A-Za-z0-9_-]{1,512}$/);
const source = z.enum([
  'ACCOUNTS',
  'GRANTS',
  'CONNECTOR_RELAY_JOURNAL',
  'CONNECTION_AUDIT',
  'BROKER_TEST_EXECUTORS',
  'SECRETS_CREDENTIAL_HISTORY',
  'SECRETS_BROKER_ACQUISITION',
  'SECRETS_BROKER_CUSTODY',
  'MODEL_PERMISSIONS',
  'PROVIDER_CLAIMS',
  'MODEL_EGRESS',
]);

export const ledgerRequest = z.strictObject({
  slot: z.enum(['personal', 'default', 'work']),
  connectionId: z.string().regex(/^[A-Za-z0-9_-]{43}$/),
  cursor: cursor.optional(),
});

const entry = z.strictObject({
  source,
  position: z.string().regex(/^[1-9]\d{0,19}$/),
  occurredAt: z.iso.datetime(),
  event: z.string().regex(/^[A-Z][A-Za-z0-9]{0,95}$/),
  operation: z.enum(['models', 'responses', 'key']).optional(),
  outcome: z
    .string()
    .regex(/^[a-z][a-z0-9_]{0,95}$/)
    .optional(),
  httpStatus: z.int().min(100).max(599).optional(),
  correlation: reference.optional(),
  relay: reference.optional(),
  acquisition: reference.optional(),
});

export const ledgerPage = z.strictObject({
  total: z.int().nonnegative(),
  events: z.array(entry).max(25),
  next: cursor.optional(),
});

export type LedgerEvent = z.infer<typeof entry>;
export type LedgerPage = z.infer<typeof ledgerPage>;

export async function readLedger(
  { provider, slot, connectionId }: { provider: 'chatgpt' | 'provider'; slot: string; connectionId: string },
  before: string | undefined,
  signal: AbortSignal,
  request: typeof fetch = fetch,
): Promise<LedgerPage | 'access-changed'> {
  const body = new URLSearchParams({ slot, connectionId });
  if (before) body.set('cursor', before);
  const response = await request('/auth/' + provider + '/ledger', {
    method: 'POST',
    body,
    credentials: 'same-origin',
    cache: 'no-store',
    redirect: 'error',
    signal,
  });
  if (provider === 'chatgpt' && (response.status === 403 || response.status === 409)) return 'access-changed';
  if (!response.ok) throw new Error('Event ledger unavailable');
  return ledgerPage.parse(await response.json());
}
