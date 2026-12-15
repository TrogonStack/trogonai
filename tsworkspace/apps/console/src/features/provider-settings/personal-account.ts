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
const slot = z
  .string()
  .regex(/^[a-z][a-z0-9_-]{0,47}$/)
  .brand<'AccountSlot'>();
export type AccountSlot = z.infer<typeof slot>;
export const defaultSlot = slot.parse('default');

export function returnedAccountSlot(search = window.location.search) {
  if (search === '?oauth=returned') return defaultSlot;
  const prefix = '?oauth=returned&slot=';
  if (search.startsWith(prefix)) return slot.safeParse(search.slice(prefix.length)).data;
}

const profile = z.strictObject({ slot, label: description });
export type AccountProfile = z.infer<typeof profile>;
const profiles = z
  .array(profile)
  .min(1)
  .max(16)
  .refine(
    (items) =>
      items.some((entry) => entry.slot === defaultSlot) &&
      new Set(items.map((entry) => entry.slot)).size === items.length &&
      new Set(items.map((entry) => entry.label.replace(/[A-Z]/g, (letter) => letter.toLowerCase()))).size ===
        items.length,
  );
const scope = {
  label: description,
  project: description,
  slot: slot.default(defaultSlot),
  accounts: profiles.optional(),
};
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

async function post(path: string, signal: AbortSignal, body?: URLSearchParams | string) {
  const response = await sessionFetch(path, {
    method: 'POST',
    signal: AbortSignal.any([signal, AbortSignal.timeout(15_000)]),
    headers: typeof body === 'string' ? { 'Content-Type': 'text/plain' } : undefined,
    body,
  });
  if (response.status === 401) throw new ConnectError('Sign in required', Code.Unauthenticated);
  return response;
}

export async function readPersonalAccount(
  selected: AccountSlot,
  signal: AbortSignal,
): Promise<PersonalAccount | undefined> {
  const body = selected === defaultSlot ? undefined : new URLSearchParams({ slot: selected });
  const response = await post('/auth/provider/status', signal, body);
  if (response.status === 404 || response.status === 204) return undefined;
  if (response.status !== 200) throw new Error('Could not check the personal account.');
  const checked = account.parse(await response.json());
  if (
    checked.slot !== selected ||
    (checked.accounts
      ? !checked.accounts.some((entry) => entry.slot === selected && entry.label === checked.label)
      : selected !== defaultSlot)
  ) {
    throw new Error('The selected account could not be verified.');
  }
  return checked;
}

export async function disconnectPersonalAccount(account: BoundAccount, signal: AbortSignal) {
  const response = await post(
    '/auth/provider/disconnect',
    signal,
    new URLSearchParams({
      ...(account.slot !== defaultSlot && { slot: account.slot }),
      connectionId: account.connectionId,
      revision: account.revision.toString(),
    }),
  );
  if (response.status !== 204) throw new Error('Could not confirm disconnection.');
}

export async function submitProviderCallback(value: string, signal: AbortSignal) {
  const path = '/auth/provider/callback';
  if (
    window.location.protocol !== 'https:' ||
    !value.startsWith(window.location.origin + path + '?') ||
    value.length > 16_384 ||
    /[^!-~]|#/.test(value)
  ) {
    throw new Error('Invalid callback address.');
  }
  const response = await post(path, signal, value);
  const location = response.headers.get('Location');
  const route = '/provider-settings';
  const returned = location?.startsWith(route) && returnedAccountSlot(location.slice(route.length));
  if (response.status !== 204 || !returned) throw new Error('Callback rejected.');
  return returned;
}
