import { Code, ConnectError } from '@connectrpc/connect';
import { z } from 'zod';

import { parsePlanAnswer } from './chatgpt-plan';
import { invalidConnectionToken, sessionFetch, validPrompt, validRevision, type SessionRequest } from './directory';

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

const profile = z.strictObject({ slot, label: description, provider: description.optional() });
export type AccountProfile = z.infer<typeof profile>;

function foldAscii(value: string) {
  return value.replace(/[A-Z]/g, (letter) => letter.toLowerCase());
}

const profiles = z
  .array(profile)
  .min(1)
  .max(16)
  .refine((items) => {
    if (!items.some((entry) => entry.slot === defaultSlot)) return false;
    if (new Set(items.map((entry) => entry.slot)).size !== items.length) return false;
    const named = items[0]?.provider !== undefined;
    const groups = new Map<string, { name: string; labels: Set<string> }>();
    for (const { provider, label } of items) {
      if ((provider !== undefined) !== named) return false;
      const name = provider ?? '';
      const key = foldAscii(name);
      const group = groups.get(key) ?? { name, labels: new Set<string>() };
      const account = foldAscii(label);
      if (group.name !== name || group.labels.has(account)) return false;
      group.labels.add(account);
      groups.set(key, group);
    }
    return true;
  });
const scope = {
  label: description,
  project: description,
  slot: slot.default(defaultSlot),
  accounts: profiles.optional(),
  authorizationOrigin: z
    .string()
    .refine((value) => {
      if (!URL.canParse(value)) return false;
      const url = new URL(value);
      return url.protocol === 'https:' && url.origin === value;
    })
    .optional(),
};
const connectionId = description.refine((id) => !invalidConnectionToken(id));
const revision = z
  .string()
  .regex(/^[1-9][0-9]{0,19}$/)
  .transform(BigInt)
  .refine(validRevision);
const binding = { ...scope, connectionId, revision };
const boundAccount = z.discriminatedUnion('state', [
  z.strictObject({
    ...binding,
    state: z.literal('active'),
    gatewayModel: z
      .string()
      .min(1)
      .max(256)
      .regex(/^[!-~]+$/)
      .optional(),
  }),
  z.strictObject({ ...binding, state: z.literal('reconnect') }),
]);
const account = z.union([
  boundAccount,
  z.strictObject({
    ...scope,
    state: z.enum(['available', 'pending', 'disconnected']),
    connectionId: connectionId.optional(),
    revision: revision.optional(),
  }),
]);

const localAccount = account.or(
  z.strictObject({
    ...scope,
    state: z.literal('available'),
    localError: z.enum(['denied', 'expired', 'failed']),
  }),
);

export type PersonalAccount = z.infer<typeof localAccount>;
export type BoundAccount = z.infer<typeof boundAccount>;

// Disconnect answers only once its cleanup is done, so it needs longer than other changes.
const limits = new Map([
  ['/auth/provider/test', 90_000],
  ['/auth/provider/disconnect', 50_000],
]);

async function post(path: string, request: SessionRequest, body?: URLSearchParams | string) {
  const response = await sessionFetch(path, {
    method: 'POST',
    signal: AbortSignal.any([request.signal, AbortSignal.timeout(limits.get(path) ?? 15_000)]),
    headers: {
      ...request.headers,
      ...(path === '/auth/provider/status' || path === '/auth/provider/test'
        ? { Accept: 'application/json' }
        : typeof body === 'string'
          ? { 'Content-Type': 'text/plain' }
          : undefined),
    },
    body,
  });
  if (response.status === 401) throw new ConnectError('Sign in required', Code.Unauthenticated);
  return response;
}

function slotBody(selected: AccountSlot) {
  return selected === defaultSlot ? undefined : new URLSearchParams({ slot: selected });
}

export async function cancelLocalSignIn(selected: AccountSlot, request: SessionRequest) {
  const response = await post('/auth/provider/cancel', request, slotBody(selected));
  if (response.status !== 204) throw new Error('Could not cancel sign-in.');
}

export async function readPersonalAccount(
  selected: AccountSlot,
  request: SessionRequest,
  local: boolean,
): Promise<PersonalAccount | undefined> {
  const response = await post('/auth/provider/status', request, slotBody(selected));
  if (response.status === 404 || response.status === 204) return undefined;
  if (response.status !== 200) throw new Error('Could not check the personal account.');
  const checked = (local ? localAccount : account).parse(await response.json());
  if (
    (local && checked.state === 'active' && checked.gatewayModel !== undefined) ||
    checked.slot !== selected ||
    (checked.accounts
      ? !checked.accounts.some((entry) => entry.slot === selected && entry.label === checked.label)
      : selected !== defaultSlot)
  ) {
    throw new Error('The selected account could not be verified.');
  }
  return checked;
}

export function validGatewayPrompt(prompt: string) {
  return prompt.length <= 2000 && validPrompt(prompt);
}

export async function testGatewayAccount(
  account: Extract<BoundAccount, { state: 'active' }>,
  prompt: string,
  request: SessionRequest,
) {
  if (!account.gatewayModel || !validGatewayPrompt(prompt)) throw new Error('Invalid gateway request.');
  const response = await post(
    '/auth/provider/test',
    request,
    new URLSearchParams({
      slot: account.slot,
      connectionId: account.connectionId,
      revision: account.revision.toString(),
      expectedModel: account.gatewayModel,
      prompt,
    }),
  );
  if (response.status === 409) throw new ConnectError('Account changed', Code.Aborted);
  const result = await parsePlanAnswer(response);
  if (
    ('model' in result && result.model !== account.gatewayModel) ||
    result.trace?.operation !== 'responses' ||
    result.trace.model !== account.gatewayModel ||
    result.trace.error !== ('error' in result ? result.error : undefined)
  ) {
    throw new Error('Could not verify the gateway response.');
  }
  return result;
}

export async function disconnectPersonalAccount(account: BoundAccount, request: SessionRequest) {
  const response = await post(
    '/auth/provider/disconnect',
    request,
    new URLSearchParams({
      ...(account.slot !== defaultSlot && { slot: account.slot }),
      connectionId: account.connectionId,
      revision: account.revision.toString(),
    }),
  );
  if (response.status !== 204) throw new Error('Could not confirm disconnection.');
}

export async function submitProviderCallback(value: string, request: SessionRequest) {
  const path = '/auth/provider/callback';
  if (
    window.location.protocol !== 'https:' ||
    !value.startsWith(window.location.origin + path + '?') ||
    value.length > 16_384 ||
    /[^!-~]|#/.test(value)
  ) {
    throw new Error('Invalid callback address.');
  }
  const response = await post(path, request, value);
  const location = response.headers.get('Location');
  const route = '/provider-settings';
  const returned = location?.startsWith(route) && returnedAccountSlot(location.slice(route.length));
  if (response.status !== 204 || !returned) throw new Error('Callback rejected.');
  return returned;
}
