import { Code, ConnectError } from '@connectrpc/connect';
import { z } from 'zod';

import { invalidConnectionToken, sessionFetch, validRevision } from './directory';

const description = z
  .string()
  .refine(
    (value) =>
      !!value.trim() &&
      value.trim() === value &&
      !/[\p{Cc}\p{Cf}\p{Cs}]/u.test(value) &&
      new TextEncoder().encode(value).length <= 256,
  );
const scope = { label: description, project: description };
const connectionId = description.refine((id) => !invalidConnectionToken(id));
const revision = z
  .string()
  .regex(/^[1-9][0-9]{0,19}$/)
  .transform(BigInt)
  .refine(validRevision);
const boundAccount = z.strictObject({
  ...scope,
  state: z.enum(['active', 'reconnect']),
  connectionId,
  revision,
});
const account = z.union([
  boundAccount,
  z.strictObject({
    ...scope,
    state: z.enum(['available', 'pending', 'disconnected']),
    connectionId: connectionId.optional(),
    revision: revision.optional(),
  }),
]);

export type PersonalAccount = z.infer<typeof account>;
export type BoundAccount = z.infer<typeof boundAccount>;

async function post(path: string, signal: AbortSignal, body?: URLSearchParams) {
  const response = await sessionFetch(path, {
    method: 'POST',
    signal: AbortSignal.any([signal, AbortSignal.timeout(15_000)]),
    body,
  });
  if (response.status === 401) throw new ConnectError('Sign in required', Code.Unauthenticated);
  return response;
}

export async function readPersonalAccount(signal: AbortSignal): Promise<PersonalAccount | undefined> {
  const response = await post('/auth/provider/status', signal);
  if (response.status === 404 || response.status === 204) return undefined;
  if (response.status !== 200) throw new Error('Could not check the personal account.');
  return account.parse(await response.json());
}

export async function disconnectPersonalAccount(account: BoundAccount, signal: AbortSignal) {
  const response = await post(
    '/auth/provider/disconnect',
    signal,
    new URLSearchParams({
      connectionId: account.connectionId,
      revision: account.revision.toString(),
    }),
  );
  if (response.status !== 204) throw new Error('Could not confirm disconnection.');
}
