import { AsyncLocalStorage } from 'node:async_hooks';

import { type BoardBinding, type BoardEventView, HttpError } from '@vercel/board';
import { ExternalEvent } from '@vercel/board/sync';
import { z } from 'zod';

export type TrogonAiWatcherRequest = (path: string, init: RequestInit) => Promise<Response>;

const identity = z.object({
  principal: z.string().min(1),
  actor: z.string().min(1),
  profile: z.null(),
});
const watch = z.record(z.string(), z.object({ tail: z.string().max(1000) }));
const syncEntries = z.array(z.object({ key: z.string().min(1).max(64), platform: z.string().min(1).max(64) })).max(32);
const registration = z.object({ owner: z.string().min(1), watch, sync: syncEntries.default([]) });
const event = z.looseObject({
  cursor: z.string().min(1),
  type: z.string().min(1),
  createdAt: z.string().min(1),
  payload: z.record(z.string(), z.unknown()),
  actor: z.looseObject({ id: z.string().min(1) }).optional(),
  message: z.looseObject({ schedule: z.unknown().optional() }).optional(),
});
const match = z.object({
  id: z.string().min(1).max(128),
  watcher: z.string().min(1),
  thread: z.string().min(1),
  lease: z.string().min(1).max(64),
  attempt: z.number().int().nonnegative(),
  event,
});
const deliveries = z.object({ matches: z.array(match).max(10) });
const inboxItem = z.object({
  id: z.string().min(1).max(128),
  key: z.string().min(1).max(64),
  thread: z.string().min(1).max(300),
  lease: z.string().min(1).max(64),
  attempt: z.number().int().nonnegative(),
  event: ExternalEvent,
  raw: z.json().default(null),
});
const inboxDeliveries = (key: string) =>
  z.object({
    items: z
      .array(inboxItem)
      .max(10)
      .refine(
        (items) =>
          new Set(items.map(({ id }) => id)).size === items.length &&
          new Set(items.map(({ thread }) => thread)).size === items.length &&
          items.every(
            (item) =>
              item.key === key &&
              item.thread === item.event.thread &&
              [item.event.channel, item.event.thread, 'subthread' in item.event ? item.event.subthread : null].every(
                (location) => location === null || location.startsWith(`${key}:`),
              ),
          ),
      ),
  });
const acknowledgment = z.object({ ok: z.literal(true) });
const refusal = z.object({ error: z.object({ code: z.string().min(1).max(100) }) });
const watcherId = /^[A-Za-z][A-Za-z0-9-]{0,31}$/;
type Intake = Readonly<{
  key: string;
  id: string;
  lease: string;
  channel: string;
  thread: string;
  signal: AbortSignal;
}>;

async function watcherResponse<T>(response: Response, schema: z.ZodType<T>): Promise<T> {
  const body: unknown = await response.json().catch(() => undefined);
  if (!response.ok) {
    const parsed = refusal.safeParse(body);
    throw new HttpError(
      response.status,
      parsed.success ? parsed.data.error.code : 'watcher_request_failed',
      'native Board watcher request failed',
    );
  }
  const parsed = schema.safeParse(body);
  if (!parsed.success) throw new HttpError(502, 'invalid_watcher_response', 'invalid native Board watcher response');
  return parsed.data;
}

function post(body: object): RequestInit {
  return { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify(body) };
}

export function createTrogonAiWatchers(requestFor: (signal: AbortSignal) => Promise<TrogonAiWatcherRequest>) {
  const inbound = new AsyncLocalStorage<Intake>();
  let bound: { binding: BoardBinding; watch: z.infer<typeof watch>; sync: z.infer<typeof syncEntries> } | undefined;
  let owner: string | undefined;
  let running: Promise<number> | undefined;

  async function processMatch(
    request: TrogonAiWatcherRequest,
    binding: BoardBinding,
    watchers: z.infer<typeof watch>,
    actor: string,
    item: z.infer<typeof match>,
    signal: AbortSignal,
  ): Promise<void> {
    signal.throwIfAborted();
    const acknowledgmentBody: { lease: string; skip?: boolean; error?: string } = { lease: item.lease };
    const ownEvent = item.event.actor?.id === `${actor}+${item.watcher.toLowerCase()}`;
    const scheduledPost = item.event.type === 'message.posted' && Boolean(item.event.message?.schedule);
    const subscribed =
      Object.hasOwn(watchers, item.watcher) ||
      (item.watcher === '@sync' && binding.subscriptions['@sync']?.kind === 'sync');
    if (!subscribed || (ownEvent && !scheduledPost)) {
      acknowledgmentBody.skip = true;
    } else {
      try {
        await binding.run(item.watcher, item.event as BoardEventView, {
          trigger: `watch:${item.watcher}:${item.id}`,
          attempt: item.attempt + 1,
        });
      } catch {
        acknowledgmentBody.error = 'watcher callback failed';
      }
    }

    signal.throwIfAborted();
    try {
      const response = await request(`/watchers/matches/${encodeURIComponent(item.id)}/ack`, post(acknowledgmentBody));
      await watcherResponse(response, acknowledgment);
    } catch (error) {
      if (
        error instanceof HttpError &&
        ((error.status === 409 && error.code === 'stale_lease') || (error.status === 404 && error.code === 'no_match'))
      )
        return;
      throw error;
    }
  }

  async function processInbox(
    request: TrogonAiWatcherRequest,
    binding: BoardBinding,
    key: string,
    item: z.infer<typeof inboxItem>,
    signal: AbortSignal,
  ): Promise<void> {
    signal.throwIfAborted();
    const body: { lease: string; error?: string } = { lease: item.lease };
    try {
      await inbound.run(
        Object.freeze({
          key,
          id: item.id,
          lease: item.lease,
          channel: item.event.channel,
          thread: item.thread,
          signal,
        }),
        () =>
          binding.receive(
            key,
            { event: item.event, raw: item.raw },
            { id: item.id, attempt: item.attempt + 1, signal },
          ),
      );
    } catch {
      body.error = 'connector callback failed';
    }
    signal.throwIfAborted();
    try {
      await watcherResponse(
        await request(`/inbox/${encodeURIComponent(key)}/${encodeURIComponent(item.id)}/ack`, post(body)),
        acknowledgment,
      );
    } catch (error) {
      if (
        error instanceof HttpError &&
        ((error.status === 409 && error.code === 'stale_lease') || (error.status === 404 && error.code === 'no_item'))
      )
        return;
      throw error;
    }
  }

  async function prepare(signal: AbortSignal, mode: 'refresh' | 'proof' = 'refresh') {
    if (!bound) throw new Error('TrogonAI watchers are not bound to a Board');
    const { binding, watch: watchers, sync } = bound;
    const request = await requestFor(signal);
    const caller = await watcherResponse(await request('/me', {}), identity);
    if (owner !== undefined && caller.principal !== owner) {
      throw new HttpError(403, 'watcher_principal_changed', 'native Board watcher principal changed');
    }
    if (mode === 'proof' && owner !== undefined) return { request, caller, binding, watchers, sync };
    const registered = await watcherResponse(
      await request('/watchers', post({ watch: watchers, ...(sync.length > 0 ? { sync } : {}) })),
      registration,
    );
    if (registered.owner !== caller.principal) {
      throw new HttpError(403, 'watcher_principal_mismatch', 'native Board watcher registration has a different owner');
    }
    if (
      Object.keys(registered.watch).length !== Object.keys(watchers).length ||
      Object.entries(watchers).some(([id, spec]) => registered.watch[id]?.tail !== spec.tail) ||
      registered.sync.length !== sync.length ||
      sync.some(
        (entry) => !registered.sync.some((saved) => saved.key === entry.key && saved.platform === entry.platform),
      )
    ) {
      throw new HttpError(502, 'invalid_watcher_registration', 'native Board returned different watcher subscriptions');
    }
    if (owner !== undefined && caller.principal !== owner)
      throw new HttpError(403, 'watcher_principal_changed', 'native Board watcher principal changed');
    owner ??= caller.principal;

    return { request, caller, binding, watchers, sync };
  }

  async function pass(signal: AbortSignal): Promise<number> {
    if (!bound) throw new Error('TrogonAI watchers are not bound to a Board');
    if (Object.keys(bound.watch).length === 0 && bound.sync.length === 0) return 0;
    const { request, caller, binding, watchers, sync } = await prepare(signal);

    let received = 0;
    for (const { key } of sync) {
      const { items } = await watcherResponse(
        await request(`/inbox/${encodeURIComponent(key)}/next?limit=10`, {}),
        inboxDeliveries(key),
      );
      const results = await Promise.allSettled(items.map((item) => processInbox(request, binding, key, item, signal)));
      const failed = results.find((result) => result.status === 'rejected');
      if (failed) throw failed.reason;
      received += items.length;
    }

    const { matches } = await watcherResponse(await request('/watchers/matches?limit=10', {}), deliveries);
    const results = await Promise.allSettled(
      matches.map((item) => processMatch(request, binding, watchers, caller.actor, item, signal)),
    );
    const failed = results.find((result) => result.status === 'rejected');
    if (failed) throw failed.reason;
    return received + matches.length;
  }

  return {
    bind(binding: BoardBinding): void {
      if (bound) throw new Error('TrogonAI watchers are already bound to a Board');
      const sync = syncEntries.parse(binding.sync);
      if (new Set(sync.map(({ key }) => key)).size !== sync.length)
        throw new Error('duplicate TrogonAI connector identifiers');
      const entries = Object.entries(binding.subscriptions).flatMap(([id, subscription]) =>
        subscription.kind === 'tail' ? [[id, { tail: subscription.tail }] as const] : [],
      );
      if (
        entries.length > 64 ||
        entries.some(([id]) => !watcherId.test(id)) ||
        new Set(entries.map(([id]) => id.toLowerCase())).size !== entries.length
      ) {
        throw new Error('invalid or duplicate TrogonAI watcher identifiers');
      }
      bound = { binding, watch: watch.parse(Object.fromEntries(entries)), sync };
    },
    async run(signal: AbortSignal = new AbortController().signal): Promise<number> {
      signal.throwIfAborted();
      running ??= pass(signal).finally(() => {
        running = undefined;
      });
      return running;
    },
    principal(): string | undefined {
      return owner;
    },
    async prepare(signal: AbortSignal): Promise<string> {
      return (await prepare(signal, 'proof')).caller.principal;
    },
    intake(): Intake | undefined {
      return inbound.getStore();
    },
  };
}
