import { createHash } from 'node:crypto';
import { once } from 'node:events';

import type { SpanExporter } from '@opentelemetry/sdk-trace';
import { z } from 'zod';

import { deploymentKey, deploymentSchema, type PlanDeployment } from '../plan-deployment.ts';
import type { ConsoleRequest, ConsoleResponse } from './console-http.ts';
import { sessionCookie } from './console-sign-in.ts';
import type { ManagedLocal } from './managed-local.ts';
import { planModels, PlanRequestError, planTurn, readJson } from './plan-responses.ts';
import {
  authorizationTraces,
  planTracerProvider,
  planTraces,
  type AuthorizationFailure,
} from './telemetry/plan-traces.ts';

const opaque = z.string().regex(/^[A-Za-z0-9_-]{43}$/);
const status = z.discriminatedUnion('state', [
  z.strictObject({
    state: z.literal('active'),
    connectionId: opaque,
    requiresReconnection: z.literal(true).optional(),
  }),
  z.strictObject({ state: z.literal('pending') }),
  z.strictObject({
    state: z.literal('available'),
    intent: z.enum(['register', 'reconnect']).optional(),
    error: z
      .enum([
        'denied',
        'workspace',
        'timeout',
        'changed',
        'cancelled',
        'expired',
        'scope',
        'failed',
        'unavailable',
        'registration',
        'mismatch',
        'busy',
      ])
      .optional(),
  }),
]);

const fields = {
  '/auth/chatgpt/status': ['slot'],
  '/auth/chatgpt/connect': ['slot', 'intent', 'deployment'],
  '/auth/chatgpt/cancel': ['slot'],
  '/auth/chatgpt/disconnect': ['slot', 'connectionId'],
  '/auth/chatgpt/models': ['slot', 'connectionId'],
  '/auth/chatgpt/test': ['slot', 'connectionId', 'model', 'prompt'],
};

type Catalog = { models: string[]; modelError?: Exclude<PlanRequestError['kind'], 'reconnect' | 'incomplete'> };
type Connection = {
  id: string;
  traces: ReturnType<typeof planTraces>;
  controller: AbortController;
  catalog?: Catalog;
  loading?: Promise<void>;
  busy: boolean;
};
type History = {
  failures: ReturnType<typeof authorizationTraces>;
  startedAt?: number;
  lastError?: AuthorizationFailure;
  connection?: Connection;
};

function json(res: ConsoleResponse, code: number, data: object) {
  res.writeHead(code, { 'Content-Type': 'application/json' }).end(JSON.stringify(data));
}

function event(res: ConsoleResponse, name: 'delta' | 'completed' | 'error', data: object) {
  if (!res.headersSent)
    res.writeHead(200, {
      'Content-Type': 'text/event-stream; charset=utf-8',
      'Cache-Control': 'no-store, no-transform',
      'X-Accel-Buffering': 'no',
    });
  return 'event: ' + name + '\ndata: ' + JSON.stringify(data) + '\n\n';
}

function clearConnection(history: History) {
  history.connection?.controller.abort();
  history.connection = undefined;
}

class Conflict extends PlanRequestError {
  readonly error: 'busy' | 'reconnect';

  constructor(error: 'busy' | 'reconnect') {
    super(error === 'busy' ? 'unavailable' : 'reconnect', undefined, 409);
    this.error = error;
  }
}

class SessionExpired extends PlanRequestError {
  constructor() {
    super('unavailable', undefined, 401);
  }
}

async function checkConflict(response: Response, compose: boolean) {
  if (compose && response.status === 401 && !response.headers.has('x-trogonai-recovery')) {
    void response.body?.cancel().catch(() => {});
    throw new SessionExpired();
  }
  if (response.status === 409) {
    const { error } = z.strictObject({ error: z.enum(['busy', 'reconnect']) }).parse(await readJson(response, 1024));
    throw new Conflict(error);
  }
  return response;
}

export function planCookie(origin: string, cookie: string | undefined, compose: boolean) {
  if (compose) return sessionCookie(cookie);
  const prefix = '__Host-trogonai-plan-' + new URL(origin).port + '=';
  const matches = cookie?.split(/;\s*/).filter((part) => part.startsWith(prefix));
  if (matches?.length === 1 && opaque.safeParse(matches[0].slice(prefix.length)).success) return matches[0];
}

export function planConsole(
  origin: string,
  backend: ManagedLocal,
  configured: PlanDeployment,
  exporter?: SpanExporter,
) {
  const deployment = deploymentSchema.parse(configured);
  const provider = planTracerProvider(exporter, deployment);
  const tracer = provider.getTracer('trogonai.console.chatgpt');
  const histories = new Map<string, History>();
  const shutdown = new AbortController();

  // The backend authenticates every request. Only retain a digest for grouping UI history.
  function historyKey(cookie: string | undefined, slot: string) {
    const binding = planCookie(origin, cookie, backend.compose);
    if (binding) return slot + ':' + createHash('sha256').update(binding).digest('base64url');
  }

  function issuedKey(cookie: string, slot: string) {
    const [pair, ...attributes] = cookie.split(/;\s*/);
    const flags = attributes.map((item) => item.toLowerCase());
    if (
      !['secure', 'httponly', 'samesite=lax', 'path=/'].every((flag) => flags.includes(flag)) ||
      flags.some((flag) => flag.startsWith('domain='))
    )
      return;
    return historyKey(pair, slot);
  }

  function discardHistory(key: string) {
    const history = histories.get(key);
    if (history) clearConnection(history);
    histories.delete(key);
  }

  function forget(cookie: string | undefined) {
    for (const slot of ['personal', 'work']) {
      const key = historyKey(cookie, slot);
      if (key) discardHistory(key);
    }
  }

  function historyFor(key: string) {
    const history: History = histories.get(key) ?? { failures: authorizationTraces(tracer) };
    histories.delete(key);
    if (histories.size >= 128) {
      const oldest = histories.keys().next().value;
      if (oldest) discardHistory(oldest);
    }
    histories.set(key, history);
    return history;
  }

  async function loadModels(connection: Connection, body: string, cookie: string) {
    const signal = AbortSignal.any([shutdown.signal, connection.controller.signal, AbortSignal.timeout(12_000)]);
    const result = await connection.traces.run({ operation: 'models' }, ({ traceparent }) =>
      planModels(async () =>
        checkConflict(
          await backend.request('/auth/chatgpt/models', body, cookie, signal, traceparent),
          backend.compose,
        ),
      ),
    );
    connection.controller.signal.throwIfAborted();
    if (!result.failure) {
      connection.catalog = { models: result.value.slice(0, 1000) };
      return;
    }
    const { kind } = result.failure;
    if (result.failure instanceof SessionExpired || result.failure instanceof Conflict || kind === 'reconnect')
      throw result.failure;
    connection.catalog = { models: [], modelError: kind === 'incomplete' ? 'unavailable' : kind };
  }

  async function control(path: string, body: string, cookie: string, key: string, res: ConsoleResponse) {
    // Disconnect answers once its cleanup is done. That can wait 5 seconds for the broker to stop and
    // 10 seconds for each of two credential store calls. Cleanup goes on after this deadline.
    const deadline = AbortSignal.timeout(path === '/auth/chatgpt/disconnect' ? 45_000 : 12_000);
    const unconfirmed = (reason: 'timeout' | 'unavailable' | 'failed') => {
      console.error(`Could not confirm ${path}: ${reason}`);
      return json(res, 503, { error: reason });
    };
    if (path === '/auth/chatgpt/connect') {
      const params = new URLSearchParams(body);
      if (!['register', 'reconnect'].includes(params.get('intent') ?? '')) return json(res, 400, { error: 'invalid' });
      if (params.get('deployment') !== deploymentKey(deployment))
        return res
          .writeHead(409, { 'Content-Type': 'text/plain' })
          .end('The deployment changed. Reload Provider Settings and try again.');
    }
    let reply;
    try {
      reply = await backend.request(path, body, cookie, AbortSignal.any([shutdown.signal, deadline]));
    } catch {
      return unconfirmed(deadline.aborted ? 'timeout' : 'unavailable');
    }
    const response = await checkConflict(reply, backend.compose);
    void response.body?.cancel().catch(() => {});
    if (response.status === 303 && path === '/auth/chatgpt/connect') {
      const location = response.headers.get('location');
      if (
        !location ||
        !/^https:\/\/auth\.openai\.com\/api\/accounts\/authorize\?[!-~]+$/.test(location) ||
        location.includes('#')
      )
        throw new Error('Invalid authorization destination');
      const history = historyFor(key);
      history.startedAt = Date.now();
      history.lastError = undefined;
      return res.writeHead(303, { Location: location }).end();
    }
    if (response.status === 204 && path !== '/auth/chatgpt/connect') {
      const history = histories.get(key);
      if (history) clearConnection(history);
      return res.writeHead(204).end();
    }
    if (response.status === 403) return json(res, 403, { error: 'reconnect' });
    return unconfirmed('failed');
  }

  async function turn(
    history: History,
    connection: Connection,
    body: string,
    cookie: string,
    model: string,
    res: ConsoleResponse,
    streaming: boolean,
  ) {
    if (connection.busy) return json(res, 409, { error: 'busy' });
    connection.busy = true;
    const closed = new AbortController();
    res.once('close', () => closed.abort());
    try {
      const deadline = AbortSignal.any([
        shutdown.signal,
        closed.signal,
        connection.controller.signal,
        AbortSignal.timeout(85_000),
      ]);
      async function preview(text: string) {
        deadline.throwIfAborted();
        if (!res.write(event(res, 'delta', { text }))) await once(res, 'drain', { signal: deadline });
      }
      function reply(status: number, data: object) {
        // Preserve HTTP errors until the first delta commits the stream.
        if (!streaming || (status !== 200 && !res.headersSent)) return json(res, status, data);
        if (deadline.aborted && res.writableNeedDrain) return res.destroy();
        return res.end(event(res, status === 200 ? 'completed' : 'error', data));
      }
      const result = await connection.traces.run(
        { operation: 'responses', model },
        ({ viaGateway, traceparent, completed }) =>
          planTurn(
            async () => {
              const response = await backend.request('/auth/chatgpt/test', body, cookie, deadline, traceparent);
              if (response.headers.get('x-trogonai-upstream') === '1') {
                viaGateway();
                return response;
              }
              return checkConflict(response, backend.compose);
            },
            model,
            deadline,
            completed,
            streaming ? preview : undefined,
          ),
      );
      if (res.destroyed) return;
      if (history.connection !== connection) return reply(409, { error: 'reconnect' });
      if (!result.failure) return reply(200, { ...result.value, trace: result.trace });
      if (result.failure instanceof SessionExpired || result.failure instanceof Conflict) throw result.failure;
      if (result.failure.kind === 'reconnect') clearConnection(history);
      const { via, httpStatus } = result.trace;
      const status = via === 'llm-gateway' && httpStatus && httpStatus >= 400 ? httpStatus : 502;
      return reply(status, { error: result.failure.kind, reason: result.failure.reason, trace: result.trace });
    } finally {
      connection.busy = false;
    }
  }

  async function route(req: ConsoleRequest, res: ConsoleResponse, body: string, showHistory: boolean) {
    const path = req.url ?? '';
    if (req.method !== 'POST' || !Object.hasOwn(fields, path)) return res.writeHead(404).end();
    const params = new URLSearchParams(body);
    const slot = params.get('slot');
    const expected = fields[path as keyof typeof fields];
    const invalid = () => json(res, 400, { error: 'invalid' });
    if (
      req.headers.origin !== origin ||
      req.headers['content-type']?.split(';')[0] !== 'application/x-www-form-urlencoded' ||
      (slot !== 'personal' && slot !== 'work') ||
      params.size !== expected.length ||
      !expected.every((key) => params.has(key))
    )
      return invalid();
    const cookie = req.headers.cookie;
    const key = historyKey(cookie, slot);
    const checking = path === '/auth/chatgpt/status';
    if (path === '/auth/chatgpt/connect' || path === '/auth/chatgpt/cancel' || path === '/auth/chatgpt/disconnect') {
      if (!key || !cookie) return json(res, 403, { error: 'reconnect' });
      return control(path, body, cookie, key, res);
    }

    if (!checking && (!key || !cookie)) return json(res, 403, { error: 'reconnect' });
    const testing = path === '/auth/chatgpt/test';
    const model = params.get('model');
    const prompt = params.get('prompt');
    if (testing && (!model || !prompt?.trim() || prompt.length > 2000)) return invalid();
    const connectionId = params.get('connectionId');
    if (!checking && !opaque.safeParse(connectionId).success) return json(res, 409, { error: 'reconnect' });

    let history = key && histories.get(key);
    if (backend.compose || checking || !history || history.connection?.id !== connectionId) {
      const signal = AbortSignal.any([shutdown.signal, AbortSignal.timeout(12_000)]);
      const response = await checkConflict(
        await backend.request('/auth/chatgpt/status', checking ? body : 'slot=' + slot, cookie, signal),
        backend.compose,
      );
      if (response.status !== 200) {
        void response.body?.cancel().catch(() => {});
        return json(res, response.status === 403 ? 403 : 503, { error: 'reconnect' });
      }
      const state = status.parse(await readJson(response, 4096));
      const cookies = response.headers.getSetCookie();
      if (backend.compose && cookies.length) throw new Error('Unexpected session change');
      const bound = cookies.length ? issuedKey(cookies[0], slot) : key;
      const canBind = checking && state.state === 'available';
      if (!bound || cookies.length > 1 || (bound !== key && !canBind))
        return json(res, checking ? 503 : 409, { error: 'reconnect' });
      if (cookies.length) res.setHeader('Set-Cookie', cookies[0]);
      if (key && key !== bound) discardHistory(key);
      if (state.state === 'active' && state.requiresReconnection) {
        discardHistory(bound);
        if (!checking) return json(res, 409, { error: 'reconnect' });
        return json(res, 200, { ...state, deployment, models: [], traces: [] });
      }
      history = historyFor(bound);
      if (state.state !== 'active') {
        clearConnection(history);
        if (!checking) return json(res, 409, { error: 'reconnect' });
        if (state.state === 'pending') {
          history.startedAt ??= Date.now();
          history.lastError = undefined;
          return json(res, 200, { ...state, deployment });
        }
        if (state.error && state.error !== history.lastError)
          history.failures.failed(state.error, history.startedAt ?? Date.now());
        history.lastError = state.error;
        history.startedAt = undefined;
        return json(res, 200, { ...state, deployment, traces: showHistory ? history.failures.recent : [] });
      }
      if (!checking && state.connectionId !== connectionId) return json(res, 409, { error: 'reconnect' });
      if (history.connection?.id !== state.connectionId) {
        clearConnection(history);
        history.connection = {
          id: state.connectionId,
          traces: planTraces(tracer),
          controller: new AbortController(),
          busy: false,
        };
        history.startedAt = undefined;
        history.lastError = undefined;
      }
    }
    const connection = history.connection;
    if (!connection || !cookie) return json(res, 409, { error: 'reconnect' });
    if (!checking && (connection.busy || connection.loading)) return json(res, 409, { error: 'busy' });
    if (!connection.catalog || path === '/auth/chatgpt/models') {
      const form =
        path === '/auth/chatgpt/models' ? body : new URLSearchParams({ slot, connectionId: connection.id }).toString();
      connection.loading ??= loadModels(connection, form, cookie).finally(() => {
        connection.loading = undefined;
      });
      try {
        await connection.loading;
      } catch (error) {
        if (
          error instanceof SessionExpired ||
          error instanceof Conflict ||
          !(error instanceof PlanRequestError) ||
          error.kind !== 'reconnect'
        )
          throw error;
        if (history.connection === connection) clearConnection(history);
        if (testing) return json(res, 409, { error: 'reconnect' });
        return json(res, 200, {
          state: 'available',
          intent: 'reconnect',
          error: 'expired',
          deployment,
          traces: showHistory ? connection.traces.recent : [],
        });
      }
    }
    if (history.connection !== connection) return json(res, 409, { error: 'reconnect' });
    if (!testing)
      return json(res, 200, {
        state: 'active',
        deployment,
        connectionId: connection.id,
        ...connection.catalog,
        traces: showHistory ? connection.traces.recent : [],
      });
    // Discovery can outlive the initiating tab on a cold Console.
    if (res.destroyed || shutdown.signal.aborted) return;
    if (!model || !connection.catalog?.models.includes(model)) return invalid();
    const streaming = req.headers.accept?.trim().toLowerCase() === 'text/event-stream';
    return turn(history, connection, body, cookie, model, res, streaming);
  }

  return {
    forget,
    async handle(req: ConsoleRequest, res: ConsoleResponse, body: string, showHistory: boolean) {
      try {
        await route(req, res, body, showHistory);
      } catch (error) {
        if (res.destroyed) return;
        if (res.headersSent) return res.destroy();
        if (error instanceof SessionExpired) {
          forget(req.headers.cookie);
          return res.writeHead(401).end();
        }
        if (error instanceof Conflict) return json(res, 409, { error: error.error });
        return json(res, 503, { error: 'unavailable' });
      }
    },
    close() {
      shutdown.abort();
      for (const history of histories.values()) clearConnection(history);
      histories.clear();
      void provider.shutdown().catch(() => {});
    },
  };
}
