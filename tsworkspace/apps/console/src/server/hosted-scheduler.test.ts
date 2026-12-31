import { spawnSync } from 'node:child_process';
import { once } from 'node:events';
import { mkdirSync, writeFileSync } from 'node:fs';
import { createServer, request, type ServerResponse } from 'node:http';
import { connect, createServer as createHttp2Server } from 'node:http2';
import type { AddressInfo } from 'node:net';
import { join, resolve } from 'node:path';

import { create, fromBinary, toBinary } from '@bufbuild/protobuf';
import { anyPack } from '@bufbuild/protobuf/wkt';
import {
  DecideRequestSchema,
  DecideResponseSchema,
  ListSchedulesRequestSchema,
  ListSchedulesResponseSchema,
  PauseScheduleSchema,
} from '@trogonai/proto';
import { describe, expect, it, onTestFinished, vi } from 'vitest';

import type { DashboardFeature } from '../lib/dashboard-features';
import { nodeLauncherEnv } from '../test/node-launcher-env.ts';
import { hostedScheduler, refuseScheduler, SchedulerSetupError } from './hosted-scheduler';
import { providerConsole } from './provider-console';
import * as bundle from './scheduler';
import type { ServiceRequest } from './service-bridge';
import { fixture, origin, session } from './testing/local-backend';

const gateway = '172.16.0.1';
const marker = '<meta name="trogonai-scheduler" content="service">';
const env = { TROGONAI_SCHEDULER_NATS_URL: 'nats://broker.invalid:4222', TROGONAI_SCHEDULER_PRINCIPAL_ID: 'alice' };
const pages: DashboardFeature[] = ['provider-settings', 'sample-dashboard'];
const listBody = toBinary(ListSchedulesRequestSchema, create(ListSchedulesRequestSchema));

const scheduler = (service: ServiceRequest) =>
  hostedScheduler(env, new Set(pages), async () => ({
    ...bundle,
    schedulerBridge: (config, _service, lookup, host) => bundle.schedulerBridge(config, service, lookup, host),
  }));

type Send = (
  path: string,
  options?: { method?: string; headers?: Record<string, string | string[]>; body?: Uint8Array },
) => Promise<{ status: number; type?: string; body: Buffer }>;

async function collect(stream: AsyncIterable<Buffer>) {
  const chunks: Buffer[] = [];
  for await (const chunk of stream) chunks.push(chunk);
  return Buffer.concat(chunks);
}

type Handler = ReturnType<typeof providerConsole>;

async function overHttp1(handler: Handler): Promise<Send> {
  const server = createServer(handler).listen(0, '127.0.0.1');
  await once(server, 'listening');
  onTestFinished(() => {
    server.closeAllConnections();
    server.close();
  });
  const { port } = server.address() as AddressInfo;
  return async (path, { method = 'GET', headers, body } = {}) => {
    const req = request({
      host: '127.0.0.1',
      port,
      path,
      method,
      headers: { host: 'localhost:8443', cookie: session, ...headers },
    });
    const sent = new Promise<void>((done) => req.end(body, () => done()));
    const [reply] = await once(req, 'response');
    const answer = { status: reply.statusCode, type: reply.headers['content-type'], body: await collect(reply) };
    await sent;
    return answer;
  };
}

async function overHttp2(handler: Handler): Promise<Send> {
  const server = createHttp2Server(handler).listen(0, '127.0.0.1');
  await once(server, 'listening');
  const peer = connect('http://127.0.0.1:' + (server.address() as AddressInfo).port);
  onTestFinished(() => {
    peer.destroy();
    server.close();
  });
  return async (path, { method = 'GET', headers: { host = 'localhost:8443', ...headers } = {}, body } = {}) => {
    const req = peer.request({
      ':method': method,
      ':scheme': 'https',
      ':authority': String(host),
      ':path': path,
      cookie: session,
      ...headers,
    });
    // The server may answer before it has read everything.
    req.on('error', () => undefined);
    req.end(body);
    const [reply] = await once(req, 'response');
    return { status: reply[':status'], type: reply['content-type'], body: await collect(req) };
  };
}

const post = { origin, 'content-type': 'application/protobuf', 'sec-fetch-site': 'same-origin' };

describe.each([
  ['HTTP/1.1', overHttp1],
  ['HTTP/2', overHttp2],
])('the scheduler bridge in the Compose Console over %s', (_protocol, over) => {
  async function hosted(answer: number | 'down' = 204) {
    const service = vi.fn<ServiceRequest>(async (subject) => ({
      data: subject.endsWith('Decide')
        ? toBinary(DecideResponseSchema, create(DecideResponseSchema, { streamPosition: 7n }))
        : toBinary(ListSchedulesResponseSchema, create(ListSchedulesResponseSchema)),
    }));
    const { handler, calls } = await fixture(
      (_call, res) => {
        if (answer === 'down') return res.destroy();
        res.writeHead(answer, answer === 204 ? { 'x-trogonai-session-seconds': '300' } : {}).end();
      },
      origin,
      gateway,
      undefined,
      pages,
      await scheduler(service),
    );
    return { send: await over(handler), service, calls };
  }

  it('names the configured operator and relays as that person', async () => {
    const { send, service, calls } = await hosted();
    const identity = await send('/__console/scheduler/identity', { headers: { 'sec-fetch-site': 'same-origin' } });
    expect(identity.status).toBe(200);
    expect(JSON.parse(identity.body.toString())).toEqual({
      principalId: 'alice',
      source: 'operator',
      scheduleIdPrefix: 'bc2ce38e6a0c5811',
      deliveryPrefix: 't3code.due.v1.person.alice.',
    });
    const list = await send('/__console/scheduler/list', { method: 'POST', headers: post, body: listBody });
    expect(list).toMatchObject({ status: 200, type: 'application/protobuf' });
    const command = anyPack(PauseScheduleSchema, create(PauseScheduleSchema, { scheduleId: 'sch_x' }));
    const decide = await send('/__console/scheduler/decide', {
      method: 'POST',
      headers: post,
      body: toBinary(DecideRequestSchema, create(DecideRequestSchema, { commandId: 'one', command })),
    });
    expect(fromBinary(DecideResponseSchema, decide.body).streamPosition).toBe(7n);
    expect(service.mock.calls.map(([subject]) => subject)).toEqual([
      't3code.scheduler.v1.person.alice.ScheduleQueryService.ListSchedules',
      't3code.scheduler.v1.person.alice.DeciderService.Decide',
    ]);
    // Every request asks again, so a sign-out counts at once.
    expect(calls.map(({ path, cookie }) => [path, cookie])).toEqual(Array(3).fill(['/auth/session', session]));
  });

  it.each([
    [401, 401, 16, 'SIGNED_OUT'],
    [403, 403, 7, 'NOT_THE_OPERATOR'],
    [500, 503, 14, 'SERVICE_UNAVAILABLE'],
    ['down', 503, 14, 'SERVICE_UNAVAILABLE'],
  ] as const)(
    'answers a session check of %s as %i in the shape the screens read',
    async (answer, status, code, reason) => {
      const { send, service } = await hosted(answer);
      for (const reply of [
        await send('/__console/scheduler/identity'),
        await send('/__console/scheduler/list', { method: 'POST', headers: post, body: listBody }),
      ]) {
        expect(reply).toMatchObject({ status, type: 'application/json' });
        expect(JSON.parse(reply.body.toString())).toEqual({ error: { code, reason, message: expect.any(String) } });
      }
      expect(service).not.toHaveBeenCalled();
    },
  );

  it('refuses a request without a cookie before it asks the backend', async () => {
    const { send, service, calls } = await hosted();
    const reply = await send('/__console/scheduler/list', {
      method: 'POST',
      headers: { ...post, cookie: 'other=1' },
      body: listBody,
    });
    expect(reply.status).toBe(401);
    expect(JSON.parse(reply.body.toString())).toMatchObject({ error: { reason: 'SIGNED_OUT' } });
    expect(calls).toEqual([]);
    expect(service).not.toHaveBeenCalled();
  });

  it('refuses another origin, another site and another host before it checks the session', async () => {
    const { send, service, calls } = await hosted();
    const { origin: _origin, ...withoutOrigin } = post;
    for (const headers of [
      withoutOrigin,
      { ...post, origin: 'https://localhost:9443' },
      { ...post, origin: 'null' },
      { ...post, origin: [origin, origin] },
      { ...post, 'sec-fetch-site': 'cross-site' },
      { ...post, 'sec-fetch-site': 'same-site' },
      { ...post, host: 'console.example:8443' },
    ])
      expect((await send('/__console/scheduler/list', { method: 'POST', headers, body: listBody })).status).toBe(403);
    for (const [name, value] of [
      ['origin', 'https://evil.example'],
      ['sec-fetch-site', 'cross-site'],
      ['host', 'console.example:8443'],
    ])
      expect((await send('/__console/scheduler/identity', { headers: { [name]: value } })).status).toBe(403);
    expect(calls).toEqual([]);
    expect(service).not.toHaveBeenCalled();
  });

  it('tells the browser that a message is too large', async () => {
    const { send, service } = await hosted();
    // More than the socket buffers hold, so the server has to discard what it refuses for the client to finish.
    const body = new Uint8Array(16 * 1024 * 1024);
    expect((await send('/__console/scheduler/decide', { method: 'POST', headers: post, body })).status).toBe(413);
    expect(service).not.toHaveBeenCalled();
    expect((await send('/__console/scheduler/identity')).status).toBe(200);
  });

  it('answers 404 for a path beside the bridge', async () => {
    const { send } = await hosted();
    for (const path of ['/__console/schedulers', '/__console/scheduler', '/__console/scheduler/../agent-vault'])
      expect((await send(path)).status).toBe(404);
  });
});

describe('the pages', () => {
  const signedIn = (_call: unknown, res: ServerResponse) =>
    void res.writeHead(204, { 'x-trogonai-session-seconds': '300' }).end();
  const service: ServiceRequest = async () => ({ data: new Uint8Array() });

  it('mark the live scheduler only when this server hosts it', async () => {
    const live = await fixture(signedIn, origin, gateway, undefined, pages, await scheduler(service));
    expect((await live.send('/provider-settings', { method: 'GET' })).text).toContain(marker);

    const plain = await fixture(signedIn, origin, gateway, undefined, pages);
    const disabled = await fixture(
      signedIn,
      origin,
      gateway,
      undefined,
      ['provider-settings'],
      await scheduler(service),
    );
    for (const { send } of [plain, disabled]) {
      expect((await send('/provider-settings', { method: 'GET' })).text).not.toContain('trogonai-scheduler');
      expect((await send('/__console/scheduler/identity', { method: 'GET', cookie: session })).status).toBe(404);
      expect((await send('/__console/scheduler/list', { cookie: session })).status).toBe(404);
    }
  });

  it('come from an unmarked build', async () => {
    const { dist } = await fixture(signedIn, origin, gateway, undefined, pages);
    writeFileSync(join(dist, 'index.html'), '<head>' + marker + '</head>');
    expect(() =>
      providerConsole({
        dist,
        origin,
        gateway,
        features: new Set(pages),
        localOAuth: { handle: vi.fn(), session: vi.fn() },
      }),
    ).toThrow('Expected an unconfigured Console build');
  });

  it('never include the server bundle', async () => {
    const { handler, dist } = await fixture(signedIn, origin, gateway, undefined, pages, await scheduler(service));
    const send = await overHttp1(handler);
    mkdirSync(join(dist, 'dist-server'));
    for (const path of ['dist-server/scheduler.js', 'assets/scheduler.js'])
      writeFileSync(join(dist, path), 'export const secret = 1;');
    const rebuilt = await overHttp1(
      providerConsole({
        dist,
        origin,
        gateway,
        features: new Set(pages),
        localOAuth: { handle: vi.fn(), session: async () => ({ status: 204, seconds: '300' }) },
      }),
    );
    for (const get of [send, rebuilt])
      for (const path of [
        '/dist-server/scheduler.js',
        '/scheduler.js',
        '/assets/scheduler.js',
        '/assets/../dist-server/scheduler.js',
        '/../dist-server/scheduler.js',
        '/src/server/scheduler.ts',
      ])
        expect((await get(path)).status).toBe(404);
  });
});

describe('the settings', () => {
  const features = new Set(pages);
  const load = vi.fn(async () => bundle);

  it('leave the bridge off, unloaded, without a NATS URL or without the schedule screens', async () => {
    const blank = { TROGONAI_SCHEDULER_NATS_URL: '', TROGONAI_SCHEDULER_PRINCIPAL_ID: 'alice' };
    expect(await hostedScheduler({}, features, load)).toBeUndefined();
    expect(await hostedScheduler(blank, features, load)).toBeUndefined();
    expect(await hostedScheduler(env, new Set(['provider-settings'] as const), load)).toBeUndefined();
    expect(load).not.toHaveBeenCalled();
    expect(() => refuseScheduler(blank)).not.toThrow();
  });

  it.each([
    [{ TROGONAI_SCHEDULER_PRINCIPAL_ID: ' ' }, /Set TROGONAI_SCHEDULER_PRINCIPAL_ID/],
    [{ TROGONAI_SCHEDULER_SESSION_URL: 'https://console.example' }, /Unset TROGONAI_SCHEDULER_SESSION_URL/],
    [
      { TROGONAI_SCHEDULER_NATS_CREDS: '/nowhere/private-name' },
      /cannot read the file that TROGONAI_SCHEDULER_NATS_CREDS/,
    ],
    [{ TROGONAI_SCHEDULER_TIMEOUT_MS: '0' }, /TROGONAI_SCHEDULER_TIMEOUT_MS must be an integer/],
  ])('stop startup for %o without repeating a value', async (changed, message) => {
    const error: unknown = await hostedScheduler({ ...env, ...changed }, features, load).catch((thrown) => thrown);
    expect(error).toBeInstanceOf(SchedulerSetupError);
    expect(String(error)).toMatch(message);
    expect(String(error)).not.toMatch(/broker\.invalid|private-name|console\.example/);
  });

  it('stop startup when the bundle is missing', async () => {
    const missing = async () => Promise.reject(new Error('Cannot find module'));
    await expect(hostedScheduler(env, features, missing)).rejects.toThrow('Run pnpm build');
  });

  it('refuse a bridge on a Console that does not admit a single operator', async () => {
    const bridge = await hostedScheduler(env, features, load);
    const localOAuth = { handle: vi.fn(), session: vi.fn() };
    expect(() => providerConsole({ dist: '/unused', origin, localOAuth, scheduler: bridge })).toThrow(
      'single operator',
    );
    for (const authMode of ['oidc', 'trusted-proxy'] as const) {
      const relay = { dist: '/unused', origin, relayPort: 9000, authMode, scheduler: bridge };
      expect(() => providerConsole(relay)).toThrow('single operator');
    }
  });

  it.each([
    ['start-provider-console.ts', {}],
    ['start-provider-console.ts', { TROGONAI_CONSOLE_AUTH_MODE: 'trusted-proxy' }],
    ['start-local-oauth.ts', {}],
  ])('stop %s with %o', (entry, mode) => {
    const { status, stderr } = spawnSync(process.execPath, [resolve('src/server', entry)], {
      env: { ...nodeLauncherEnv, PATH: process.env.PATH, HOME: process.env.HOME, ...env, ...mode },
      encoding: 'utf8',
      timeout: 15_000,
    });
    expect(status).toBe(1);
    expect(stderr).toContain('TROGONAI_SCHEDULER_NATS_URL works only in the Compose Console');
    expect(stderr).not.toContain('broker.invalid');
  });
});
