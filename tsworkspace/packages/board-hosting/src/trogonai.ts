import { createHash } from 'node:crypto';

import {
  type Backend,
  type BoardBinding,
  type Caller,
  HttpError,
  type Method,
  type Protocol,
  type ProtocolMethods,
  type SelfCaller,
  type VerifiedCaller,
} from '@vercel/board';
import { z } from 'zod';

import { callHelper } from './trogonai-helpers.ts';
import { routes } from './trogonai-routes.ts';
import { callSource } from './trogonai-sources.ts';
import { createTrogonAiWatchers } from './trogonai-watchers.ts';

type ResolveCredential<T> = (caller: T, signal: AbortSignal) => string | null | Promise<string | null>;

export type TrogonAiBackend = Backend & {
  runWatchers(signal?: AbortSignal): Promise<number>;
};

export type TrogonAiBackendOptions = {
  url: string | URL;
  credentialFor: ResolveCredential<VerifiedCaller>;
  selfCredential?: ResolveCredential<SelfCaller>;
  trust: NonNullable<Backend['trust']>;
  fetch?: typeof fetch;
};

const permissions = ['read', 'post', 'react', 'label', 'manage'] as const;
const tokenSchema = z.string().regex(/^[A-Za-z0-9._~+/-]+=*$/);
const profileName = z.string().regex(/^[A-Za-z][A-Za-z0-9-]{0,31}$/);
const errorBody = z.object({ error: z.object({ code: z.string(), message: z.string(), hint: z.string().optional() }) });
const identityBody = z.object({ principal: z.string(), actor: z.string() });
const responseBody = z.record(z.string(), z.json());
const syncEntries = z
  .array(z.object({ key: z.string().min(1).max(64), platform: z.string().min(1).max(64) }))
  .refine((entries) => new Set(entries.map(({ key }) => key)).size === entries.length);
const discoveryBody = z.looseObject({
  version: z.string().min(1),
  url: z.string().url(),
  audience: z.string().min(1),
  team_id: z.string().min(1).nullable(),
  project_id: z.string().min(1).nullable(),
  sync: syncEntries,
  name: z.string().optional(),
  wake_by_path: z.boolean().optional(),
});
const mountIdentity = z.object({
  url: z.string().url(),
  project: z.object({ id: z.string().min(1).nullable(), teamId: z.string().min(1).nullable() }),
});
const opaqueId = z
  .string()
  .min(1)
  .refine((value) => value !== '.' && value !== '..');
const byteLength = z.coerce.number().int().nonnegative().safe();
const derivedId = /^[0-9a-f]{8}-[0-9a-f]{4}-8[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/;
const keyedMethods = new Set<Method>(['post', 'posted', 'createTask', 'createTasks', 'createdTasks']);
const syncMethods = new Set<Method>([
  'syncImport',
  'syncReceipt',
  'syncThread',
  'syncFind',
  'syncCopies',
  'inboxPush',
  'inboxNext',
  'inboxAck',
  'inbox',
]);

function gatewayUrl(value: string | URL): string {
  const url = new URL(value);
  const loopback = ['localhost', '127.0.0.1', '[::1]'].includes(url.hostname);
  if (
    (url.protocol !== 'https:' && !(url.protocol === 'http:' && loopback)) ||
    url.username ||
    url.password ||
    url.search ||
    url.hash
  ) {
    throw new TypeError(
      'The Board gateway must be an HTTPS URL or a loopback HTTP URL, without credentials, a query, or a fragment',
    );
  }
  return url.href.replace(/\/+$/, '');
}

function profileHeader(name: string, avatar: string | null | undefined): string {
  const profile = profileName.safeParse(name);
  if (!profile.success) throw new HttpError(400, 'invalid_profile', 'Invalid Board profile name');
  if (!avatar) return profile.data;
  const url = URL.parse(avatar);
  if (!url) throw new HttpError(400, 'invalid_profile', 'Invalid Board profile avatar');
  return `${profile.data};avatar="${url.href.replace(/[\\"]/g, '\\$&')}"`;
}

function effectiveScope({ identity }: VerifiedCaller): string | undefined {
  const { access, scope } = identity.principal;
  if (scope === undefined && permissions.every((permission) => access.everywhere(permission))) return undefined;
  return (
    Object.entries(access.summary())
      .map(
        ([pattern, allowed]) =>
          `${pattern}=${permissions.filter((permission) => allowed.includes(permission)).join(',')}`,
      )
      .join(';') || '*='
  );
}

function profileOf(caller: Caller): string | undefined {
  if ('identity' in caller) {
    const { author, actor } = caller.identity;
    if (author.profile === null) return undefined;
    return profileHeader(actor.name.toLowerCase() === author.profile ? actor.name : author.profile, actor.avatar);
  }
  if (caller.origin.via?.kind === 'engine') return undefined;
  const profile = 'profile' in caller ? caller.profile : caller.self;
  if (profile === null || profile === undefined) return undefined;
  if (typeof profile === 'string') return profileHeader(profile, null);
  return profileHeader(profile.name, profile.avatar);
}

function queryOf(fields: Record<string, unknown>): string {
  const query = new URLSearchParams();
  for (const [key, value] of Object.entries(fields)) {
    if (value === undefined || value === null || value === false) continue;
    if (key === 'label' && Array.isArray(value)) {
      for (const [label, values] of z.array(z.tuple([z.string(), z.array(z.string()).nullable()])).parse(value)) {
        query.append(key, values === null ? label : `${label}=${values.join('|')}`);
      }
    } else if (Array.isArray(value)) {
      for (const item of value) query.append(key, String(item));
    } else {
      query.set(key, String(value));
    }
  }
  const text = query.toString();
  return text ? `?${text}` : '';
}

function pathOf(template: string, fields: Record<string, unknown>): string {
  return template.replace(/:(\w+)/g, (_, name: string) => {
    const segment = opaqueId.safeParse(fields[name]);
    if (!segment.success) throw new HttpError(400, 'invalid_request', 'Invalid Board resource ID');
    delete fields[name];
    return encodeURIComponent(segment.data);
  });
}

function attachment(id: string, response: Response): Protocol['attachment']['output'] {
  const encoded = response.headers.get('content-disposition')?.match(/filename\*=UTF-8''([^;]+)/i)?.[1];
  const length = response.headers.get('content-length');
  const size = byteLength.safeParse(length);
  if (!encoded || length === null || !size.success || !response.body) {
    throw new HttpError(502, 'invalid_gateway_response', 'Board returned incomplete file metadata');
  }
  let name: string;
  try {
    name = decodeURIComponent(encoded);
  } catch {
    throw new HttpError(502, 'invalid_gateway_response', 'Board returned an invalid file name');
  }
  return {
    attachment: { id, name, type: response.headers.get('content-type') ?? 'application/octet-stream', size: size.data },
    data: response.body,
  };
}

async function responseJson(response: Response, signal: AbortSignal): Promise<unknown> {
  try {
    return await response.json();
  } catch {
    signal.throwIfAborted();
    throw new HttpError(502, 'invalid_gateway_response', 'Board returned invalid JSON');
  }
}

function parseResponse(body: unknown) {
  const parsed = responseBody.safeParse(body);
  if (!parsed.success) throw new HttpError(502, 'invalid_gateway_response', 'Board returned an invalid response');
  return parsed.data;
}

async function discovery(
  body: unknown,
  binding: BoardBinding,
  signal: AbortSignal,
): Promise<Protocol['discovery']['output']> {
  const native = discoveryBody.safeParse(body);
  const local = syncEntries.safeParse(binding.sync);
  if (!native.success || !local.success)
    throw new HttpError(502, 'invalid_gateway_response', 'Board returned invalid discovery metadata');
  const entries = new Map<string, z.infer<typeof syncEntries>[number]>();
  for (const entry of [...local.data, ...native.data.sync]) if (!entries.has(entry.key)) entries.set(entry.key, entry);
  const sync = [...entries.values()];
  const url = binding.url();
  if (url === null) return { ...native.data, sync };
  const mounted = mountIdentity.safeParse({ url, project: await binding.project() });
  signal.throwIfAborted();
  if (!mounted.success) throw new HttpError(502, 'invalid_gateway_response', 'Board returned invalid mount metadata');
  return {
    ...native.data,
    url: mounted.data.url,
    audience: mounted.data.url,
    project_id: mounted.data.project.id,
    team_id: mounted.data.project.teamId,
    sync,
  };
}

export function trogonAiBackend(options: TrogonAiBackendOptions): TrogonAiBackend {
  const base = gatewayUrl(options.url);
  const doFetch = options.fetch ?? globalThis.fetch;
  let binding: BoardBinding | undefined;

  async function send(path: string, init: RequestInit & { signal: AbortSignal }): Promise<Response> {
    let response: Response;
    try {
      response = await doFetch(base + path, { ...init, redirect: 'error' });
    } catch {
      init.signal.throwIfAborted();
      throw new HttpError(502, 'gateway_unavailable', 'Board gateway did not answer');
    }
    if (response.ok) return response;
    const failure = errorBody.safeParse(await response.json().catch(() => null));
    init.signal.throwIfAborted();
    const status = response.status >= 400 && response.status <= 599 ? response.status : 502;
    if (!failure.success)
      throw new HttpError(status, status === 404 ? 'not_found' : 'gateway_error', 'Board gateway refused the request');
    const { code, message, hint } = failure.data.error;
    const retry = response.headers.get('retry-after');
    const retryAfter = retry !== null && /^\d+$/.test(retry) ? Number(retry) : undefined;
    throw new HttpError(status, code, message, { hint, retryAfter });
  }

  async function headersFor(caller: Caller, signal: AbortSignal): Promise<Headers> {
    const verified = 'identity' in caller;
    const token = tokenSchema.safeParse(
      await (verified ? options.credentialFor(caller, signal) : options.selfCredential?.(caller, signal)),
    );
    if (!token.success) throw new HttpError(401, 'unauthorized', 'No Board gateway credential for this caller');
    const headers = new Headers({ authorization: `Bearer ${token.data}` });
    const profile = profileOf(caller);
    if (profile !== undefined) headers.set('x-board-profile', profile);
    const scope = verified ? effectiveScope(caller) : caller.can;
    if (scope !== undefined) headers.set('x-board-can', scope);
    return headers;
  }

  async function call<M extends Method>(
    method: M,
    caller: Caller,
    input: Protocol[M]['input'],
    signal: AbortSignal,
  ): Promise<Protocol[M]['output']> {
    const engine = !('identity' in caller) && caller.origin.via?.kind === 'engine';
    const intake = engine ? watchers.intake() : undefined;
    if (intake) signal = AbortSignal.any([signal, intake.signal]);
    signal.throwIfAborted();
    if (!binding) throw new HttpError(500, 'backend_unbound', 'Mount the TrogonAI backend with board() first');
    if ('identity' in caller && syncMethods.has(method) && !caller.identity.principal.access.everywhere('sync')) {
      throw new HttpError(403, 'forbidden', 'The Board sync operation requires full sync access');
    }
    const route = routes[method];
    const fields: Record<string, unknown> = { ...input };
    const headers = method === 'discovery' ? new Headers() : await headersFor(caller, signal);
    const source = method === 'readSource' || method === 'joinSource';
    const helper = method === 'typing' || method === 'synced' || method === 'linked';
    let nativeIdentity: z.infer<typeof identityBody> | undefined;
    const selfKey =
      !('identity' in caller) && keyedMethods.has(method) && typeof fields.id === 'string' && derivedId.test(fields.id)
        ? fields.id
        : undefined;
    const watcher = caller.origin.via?.kind === 'watcher';
    const worker = watcher || (engine && watchers.principal() !== undefined);
    if (method !== 'discovery' && ('identity' in caller || worker || selfKey !== undefined || source || helper)) {
      const response = await send('/me', { headers, method: 'GET', signal });
      const body = await responseJson(response, signal);
      const checked = identityBody.safeParse(body);
      if (!checked.success)
        throw new HttpError(502, 'invalid_gateway_response', 'Board returned an invalid caller identity');
      nativeIdentity = checked.data;
      if (
        'identity' in caller &&
        (checked.data.principal !== caller.identity.principal.id || checked.data.actor !== caller.identity.actor.id)
      ) {
        throw new HttpError(
          403,
          'gateway_identity_mismatch',
          'Board gateway credential does not belong to the verified caller',
        );
      }
      if (worker && checked.data.principal !== watchers.principal()) {
        throw new HttpError(
          403,
          'gateway_identity_mismatch',
          'Board callback credential does not belong to the registered principal',
        );
      }
      if (method === 'me') return parseResponse(body) as Protocol[M]['output'];
      if (selfKey !== undefined) {
        const hash = createHash('sha256').update(`board-key\u001f${selfKey}`).digest('hex').slice(0, 32);
        fields.id = `key:${checked.data.principal}:${hash}`;
      }
    }
    if (method === 'syncImport' && intake) {
      headers.set('x-board-inbox-id', intake.id);
      headers.set('x-board-inbox-lease', intake.lease);
    }
    if ((source || helper) && nativeIdentity) {
      if (source && !binding.sync.some(({ key }) => key === fields.key))
        throw new HttpError(404, 'not_synced_here', 'This Board does not run the requested connector');
      const owner = await watchers.prepare(signal);
      const own = await headersFor(
        { self: null, profile: null, origin: { via: { kind: 'client', name: null } } },
        signal,
      );
      const proofHeaders = new Headers(headers);
      proofHeaders.set('content-type', 'application/json');
      const connectorAuthorization = own.get('authorization');
      if (connectorAuthorization === null)
        throw new HttpError(401, 'unauthorized', 'No Board gateway credential for this connector');
      proofHeaders.set('x-board-connector-authorization', connectorAuthorization);
      if (helper)
        return callHelper(
          binding,
          method,
          input as Protocol['typing']['input'],
          nativeIdentity,
          owner,
          async (path, body) =>
            responseJson(
              await send(path, {
                method: body === undefined ? 'GET' : 'POST',
                headers: body === undefined ? headers : proofHeaders,
                body: body === undefined ? undefined : JSON.stringify(body),
                signal,
              }),
              signal,
            ),
          signal,
        ) as Promise<Protocol[M]['output']>;
      return callSource(
        binding,
        method,
        input as Protocol['readSource']['input'],
        nativeIdentity,
        owner,
        async (target, message) =>
          responseJson(
            await send(`/sources/${encodeURIComponent(String(fields.key))}/access`, {
              method: 'POST',
              headers: proofHeaders,
              body: JSON.stringify({ target, ...(message === undefined ? {} : { message }) }),
              signal,
            }),
            signal,
          ),
        signal,
      ) as Promise<Protocol[M]['output']>;
    }
    const path = pathOf(route.path, fields);

    let body: RequestInit['body'];
    if (method === 'upload') {
      const upload = input as Protocol['upload']['input'];
      if (upload.name !== null) headers.set('x-board-filename', encodeURIComponent(upload.name));
      if (upload.type !== null) headers.set('content-type', upload.type);
      body = new Uint8Array(upload.data);
    } else if (route.method === 'POST') {
      headers.set('content-type', 'application/json');
      body = JSON.stringify(fields);
    }
    const query = route.method === 'GET' ? queryOf(fields) : '';
    const response = await send(path + query, { method: route.method, body, headers, signal });
    if (method === 'attachment')
      return attachment((input as Protocol['attachment']['input']).id, response) as Protocol[M]['output'];
    const output = await responseJson(response, signal);
    return (
      method === 'discovery' ? await discovery(output, binding, signal) : parseResponse(output)
    ) as Protocol[M]['output'];
  }

  function method<M extends Method>(name: M) {
    return (caller: Caller, input: Protocol[M]['input'], signal: AbortSignal) => call(name, caller, input, signal);
  }

  const watchers = createTrogonAiWatchers(async (signal) => {
    const caller: SelfCaller = { self: null, profile: null, origin: { via: { kind: 'client', name: null } } };
    const headers = await headersFor(caller, signal);
    return (path, init) => {
      const requestHeaders = new Headers(init.headers);
      for (const [key, value] of headers) requestHeaders.set(key, value);
      return send(path, { ...init, headers: requestHeaders, signal });
    };
  });
  const entries = (Object.keys(routes) as Method[]).map((name) => [name, method(name)] as const);
  return {
    ...(Object.fromEntries(entries) as ProtocolMethods),
    routes: [],
    keeps: true,
    settlesMentions: true,
    sendsSchedulesHere: false,
    trust: options.trust,
    runWatchers: (signal) => watchers.run(signal),
    bind: (next) => {
      if (binding) throw new Error('Create one TrogonAI backend per board() mount');
      watchers.bind(next);
      binding = next;
    },
  };
}
