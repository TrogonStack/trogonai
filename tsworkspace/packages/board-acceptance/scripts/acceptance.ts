import { createHash, createHmac, randomUUID } from 'node:crypto';
import dgram from 'node:dgram';
import dns from 'node:dns';
import { readFile, readdir, writeFile } from 'node:fs/promises';
import http from 'node:http';
import https from 'node:https';
import { createRequire, syncBuiltinESMExports } from 'node:module';
import net from 'node:net';
import { dirname, join, resolve } from 'node:path';
import tls from 'node:tls';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { parseArgs } from 'node:util';

import type { InboxItem } from '@vercel/board';
import type { ExternalFile, SyncContext, SyncFn } from '@vercel/board/sync';
import type { SlackClient } from '@vercel/board/sync-slack';
import { z } from 'zod';

type Hosting = typeof import('@trogonai/board-hosting');
const hash = (value: Uint8Array | string) => createHash('sha256').update(value).digest('hex');
const sourceSchema = z.strictObject({ revision: z.string().regex(/^[0-9a-f]{40}$/), dirty: z.boolean() });
const sha256Schema = z.string().regex(/^[0-9a-f]{64}$/);
export const acceptanceInputSchema = z.strictObject({ source: sourceSchema });
const scenarioIds = [
  'mounted_authentication',
  'slack_post',
  'slack_edit',
  'slack_reply',
  'file_bytes',
  'retry_after_import',
  'recreated_worker',
  'duplicate_delivery',
  'current_grant_revocation',
  'slack_provider_normalization',
  'network_boundary',
] as const;
const scenarioSchema = z
  .strictObject({
    id: z.enum(scenarioIds),
    status: z.enum(['passed', 'failed']),
    assertions: z.array(z.string().regex(/^[a-z][a-z0-9_]+$/)),
    failure: z
      .string()
      .regex(/^[a-z][a-z0-9_]+$/)
      .optional(),
  })
  .superRefine((scenario, context) => {
    if (scenario.status === 'passed' && (scenario.assertions.length === 0 || scenario.failure !== undefined))
      context.addIssue({ code: 'custom', message: 'A passed scenario requires assertions and no failure' });
    if (scenario.status === 'failed' && scenario.failure === undefined)
      context.addIssue({ code: 'custom', message: 'A failed scenario requires a failure code' });
  });
export const acceptanceReportSchema = z
  .strictObject({
    schemaVersion: z.literal(1),
    mode: z.literal('mock'),
    profile: z.literal('offline'),
    status: z.enum(['passed', 'failed']),
    source: sourceSchema,
    sourceVerification: z.literal('caller_supplied_build_metadata'),
    fingerprints: z.strictObject({
      runnerSha256: sha256Schema,
      hostingDistSha256: sha256Schema,
      sdkVersion: z.literal('0.57.0'),
    }),
    actual: z.tuple([
      z.literal('compiled_trogonBoard_exports'),
      z.literal('pinned_board_sdk'),
      z.literal('sdk_sync_hooks'),
      z.literal('mounted_http_router'),
      z.literal('backend_runWatchers'),
      z.literal('trogonAiBlob_adapter'),
      z.literal('stock_SlackProvider_and_Chat_SDK_adapter'),
    ]),
    simulated: z.tuple([
      z.literal('Board_gateway'),
      z.literal('JetStream_journal'),
      z.literal('SpiceDB_grants'),
      z.literal('OIDC_identity_verification'),
      z.literal('Slack_Web_API_and_file_transport'),
      z.literal('next_nats_blob_client'),
    ]),
    scenarios: z.array(scenarioSchema),
  })
  .superRefine((report, context) => {
    if (
      new Set(report.scenarios.map(({ id }) => id)).size !== scenarioIds.length ||
      report.scenarios.length !== scenarioIds.length
    )
      context.addIssue({ code: 'custom', message: 'Every acceptance scenario must be reported exactly once' });
    if ((report.status === 'passed') !== report.scenarios.every(({ status }) => status === 'passed'))
      context.addIssue({ code: 'custom', message: 'Overall status must agree with scenario results' });
  });
export type AcceptanceReport = z.infer<typeof acceptanceReportSchema>;

const key = 'acceptance';
const channel = 'acceptance';
const app = 'http://localhost:4190/api/board';
const gateway = 'http://localhost:4191/compat/vercel';
const actor = { id: `${key}:user:UMOCK`, handle: 'mock-user', name: 'Mock User', avatar: null, isBot: false };
const fileBytes = new TextEncoder().encode('Board acceptance attachment\n');
const bodySchema = z.looseObject({
  op: z.string().optional(),
  id: z.string().optional(),
  text: z.string().optional(),
  channel: z.string().optional(),
  re: z.string().nullable().optional(),
  attachments: z.array(z.string()).optional(),
  origin: z.looseObject({ thread: z.string(), message: z.string() }).nullable().optional(),
  source: z.looseObject({ thread: z.string() }).optional(),
});
type Message = {
  id: string;
  channel: string;
  text: string;
  re: string | null;
  origin: Record<string, unknown> | null;
  attachments: { id: string; name: string; type: string; size: number }[];
  links: unknown[];
  labels: Record<string, string>;
  reactions: Record<string, unknown>;
  by?: object;
  from?: string | null;
  noSync?: boolean;
  deleted?: boolean;
  replyTo?: string | null;
};
type Entry = InboxItem & { settled: boolean; failures: number };

class MockGateway {
  messages = new Map<string, Message>();
  externalMessages = new Map<string, string>();
  threads = new Map<string, string>();
  inbox = new Map<string, Entry>();
  blobs = new Map<string, { bytes: Uint8Array; contentType: string }>();
  files = new Map<string, { id: string; name: string; type: string; size: number }>();
  acknowledgments: { id: string; error: boolean }[] = [];
  imports: { id: string; lease: string; message: string }[] = [];
  allowPerson = true;
  allowConnector = true;
  outbound = false;
  matches: Record<string, unknown>[] = [];
  receipts = new Map<string, Record<string, unknown>>();
  outgoingAcks: { id: string; message: string | null; receiptAtAck: boolean; error: boolean; skip: boolean }[] = [];
  matchedMessages = new Map<string, string>();
  routeCounts = new Map<string, number>();
  syncLookups: { exists: boolean; targets: number }[] = [];
  private eventSequence = 0;
  registered: Record<string, unknown> = { owner: 'mock-worker', watch: {}, sync: [{ key, platform: 'slack' }] };
  private blob: ReturnType<Hosting['trogonAiBlob']>;

  constructor(hosting: Hosting) {
    this.blob = hosting.trogonAiBlob({
      put: async (path, bytes, options) => {
        check(
          options.access === 'private' && !options.allowOverwrite && !options.addRandomSuffix,
          'private_immutable_blob_options',
        );
        check(!this.blobs.has(path), 'mock_blob_has_no_overwrite');
        this.blobs.set(path, { bytes: bytes.slice(), contentType: options.contentType });
      },
      get: async (path, options) => {
        check(options.access === 'private', 'private_blob_read');
        const found = this.blobs.get(path);
        return found
          ? {
              statusCode: 200,
              stream: new Blob([new Uint8Array(found.bytes)]).stream(),
              blob: { contentType: found.contentType },
            }
          : null;
      },
    });
  }

  enqueue(id: string, event: InboxItem['event']) {
    if (this.inbox.has(id)) return;
    this.inbox.set(id, {
      id,
      key,
      thread: event.thread,
      event,
      raw: { fixture: 'mock_slack' },
      lease: `mock-${hash(id).slice(0, 16)}`,
      attempt: 0,
      settled: false,
      failures: 0,
    });
  }

  matched(message: Message, type: 'message.posted' | 'message.edited') {
    const sequence = ++this.eventSequence;
    this.matchedMessages.set(`out-${sequence}`, message.id);
    this.matches.push({
      id: `out-${sequence}`,
      watcher: '@sync',
      thread: message.re ?? message.id,
      lease: `mock-outgoing-${sequence}`,
      attempt: 0,
      event: {
        cursor: `mock-cursor-${sequence}`,
        type,
        createdAt: '2026-01-01T00:00:00Z',
        actor: { id: 'vercel:user:mock-writer' },
        payload: { id: message.id, thread: message.re ?? message.id, from: null, noSync: false },
        message,
      },
    });
  }

  fetch: typeof fetch = async (input, init) => {
    const request = new Request(input, init);
    const url = new URL(request.url);
    check(url.origin === new URL(gateway).origin, 'gateway_origin_is_mock');
    const path = url.pathname.slice('/compat/vercel'.length);
    this.routeCounts.set(path, (this.routeCounts.get(path) ?? 0) + 1);
    const credential = request.headers.get('authorization');
    const person = credential === 'Bearer mock-person';
    const connector = credential === 'Bearer mock-connector';
    if (!person && !connector) return refused(401, 'unauthorized');
    if ((person && !this.allowPerson) || (connector && !this.allowConnector)) return refused(403, 'forbidden');
    if (path === '/me')
      return Response.json({
        principal: person ? 'vercel:user:mock-writer' : 'mock-worker',
        actor: person ? 'vercel:user:mock-writer' : 'mock-worker',
        profile: null,
      });
    if (path === '/watchers') {
      if (request.method === 'GET') return Response.json({ watchers: [this.registered] });
      this.registered = { owner: 'mock-worker', ...((await request.json()) as object) };
      return Response.json(this.registered);
    }
    if (path === '/watchers/matches') return Response.json({ matches: this.matches.splice(0) });
    if (path.startsWith('/watchers/matches/') && path.endsWith('/ack')) {
      const body = z.object({ error: z.string().optional(), skip: z.boolean().optional() }).parse(await request.json());
      const id = decodeURIComponent(path.slice('/watchers/matches/'.length, -'/ack'.length));
      const message = this.matchedMessages.get(id) ?? null;
      this.outgoingAcks.push({
        id,
        message,
        receiptAtAck: message !== null && this.receipts.has(message),
        error: body.error !== undefined,
        skip: body.skip === true,
      });
      return Response.json({ ok: true });
    }
    if (path === '/actors')
      return Response.json({
        actors: [
          { id: 'vercel:user:mock-writer', kind: 'person', handle: 'mock-writer', name: 'Mock Writer', avatar: null },
        ],
      });
    if (path === '/sync/copies')
      return Response.json({
        copies: Object.fromEntries(url.searchParams.getAll('message').map((id) => [id, this.receipts.get(id) ?? {}])),
      });
    if (path === '/sync/receipts') {
      const body = z
        .object({
          kind: z.string(),
          message: z.string(),
          target: z.string(),
          external: z.object({ thread: z.string(), message: z.string() }).optional(),
          files: z.array(z.string()).nullable().optional(),
        })
        .parse(await request.json());
      const copies = this.receipts.get(body.message) ?? {};
      copies[body.target] = {
        ...z.record(z.string(), z.unknown()).parse(copies[body.target] ?? {}),
        ...body.external,
        ...(body.files !== undefined ? { files: body.files } : {}),
      };
      this.receipts.set(body.message, copies);
      return Response.json({ ok: true });
    }
    if (path === `/inbox/${key}/next`) {
      const entry = [...this.inbox.values()].find((item) => !item.settled);
      return Response.json({ items: entry ? [entry] : [] });
    }
    const ack = path.match(/^\/inbox\/acceptance\/([^/]+)\/ack$/);
    if (ack) {
      const entry = this.inbox.get(decodeURIComponent(ack[1]!));
      const body = z.object({ lease: z.string(), error: z.string().optional() }).parse(await request.json());
      check(entry !== undefined && entry.lease === body.lease, 'ack_has_current_mock_lease');
      this.acknowledgments.push({ id: entry.id, error: body.error !== undefined });
      entry.settled = body.error === undefined;
      if (!entry.settled) {
        entry.failures++;
        entry.attempt++;
        entry.lease = `mock-${hash(entry.id).slice(0, 16)}-${entry.attempt}`;
      }
      return Response.json({ ok: true });
    }
    if (path === '/sync/find') {
      const thread = url.searchParams.get('thread') ?? '';
      return Response.json({
        thread: this.threads.get(thread) ?? null,
        message: this.externalMessages.get(`${thread}|${url.searchParams.get('message')}`) ?? null,
      });
    }
    if (path.startsWith('/sync/threads/')) {
      const root = decodeURIComponent(path.slice('/sync/threads/'.length));
      const targets = [...this.threads.keys()].filter((value) => this.threads.get(value) === root);
      this.syncLookups.push({ exists: this.messages.has(root), targets: targets.length });
      return Response.json({
        thread: root,
        root,
        channel,
        targets,
        external: Object.fromEntries(targets.map((value) => [value, value])),
      });
    }
    if (path === '/attachments' && request.method === 'POST') {
      const bytes = new Uint8Array(await request.arrayBuffer());
      const id = `att_${randomUUID()}`;
      if (!this.files.has(id))
        await this.blob.put(
          `acceptance/${id}`,
          bytes,
          request.headers.get('content-type') ?? 'application/octet-stream',
        );
      const attachment = {
        id,
        name: decodeURIComponent(request.headers.get('x-board-filename') ?? 'file'),
        type: request.headers.get('content-type') ?? 'application/octet-stream',
        size: bytes.length,
      };
      this.files.set(id, attachment);
      return Response.json({ attachment });
    }
    if (path.startsWith('/attachments/')) {
      const id = decodeURIComponent(path.slice('/attachments/'.length));
      const attachment = this.files.get(id);
      const found = await this.blob.get(`acceptance/${id}`);
      if (!attachment || !found) return refused(404, 'not_found');
      return new Response(found.data instanceof Uint8Array ? new Uint8Array(found.data) : found.data, {
        headers: {
          'content-type': attachment.type,
          'content-length': String(attachment.size),
          'content-disposition': `attachment; filename*=UTF-8''${encodeURIComponent(attachment.name)}`,
        },
      });
    }
    if (path === '/sync/imports') {
      const body = bodySchema.parse(await request.json());
      const id = request.headers.get('x-board-inbox-id');
      const lease = request.headers.get('x-board-inbox-lease');
      check(id !== null && lease !== null, 'worker_import_has_inbox_proof');
      const entry = this.inbox.get(id);
      check(entry !== undefined && !entry.settled && entry.lease === lease, 'worker_import_has_current_mock_lease');
      const external = body.origin ? `${body.origin.thread}|${body.origin.message}` : '';
      if (body.op === 'edit') {
        const found = this.messages.get(this.externalMessages.get(external) ?? '');
        check(found !== undefined, 'edit_targets_existing_mock_import');
        found.text = body.text ?? found.text;
        this.imports.push({ id, lease, message: found.id });
        return Response.json({ message: found.id });
      }
      if (body.op === 'links' || body.op === 'label')
        return Response.json({ message: this.externalMessages.get(external) ?? body.id });
      check(body.op === 'post', 'supported_mock_import_operation');
      const message = this.externalMessages.get(external) ?? body.id ?? `message-${this.messages.size + 1}`;
      if (!this.messages.has(message)) {
        this.messages.set(message, {
          id: message,
          channel: body.channel ?? channel,
          text: body.text ?? '',
          re: body.re ?? null,
          origin: body.origin ?? null,
          attachments: (body.attachments ?? []).map((file) => this.files.get(file)!),
          links: [],
          labels: {},
          reactions: {},
          from: key,
          noSync: false,
          deleted: false,
          replyTo: null,
          by: { actor: actor.id, principal: 'mock-worker', profile: null },
        });
        if (external) this.externalMessages.set(external, message);
        if (body.source) this.threads.set(body.source.thread, body.re ?? message);
      }
      this.imports.push({ id, lease, message });
      return Response.json({ message });
    }
    if (path === '/messages' && request.method === 'POST') {
      const body = bodySchema.parse(await request.json());
      const message: Message = {
        id: `person-${this.messages.size}`,
        channel: body.channel ?? channel,
        text: body.text ?? '',
        re: body.re ?? null,
        origin: null,
        attachments: (body.attachments ?? []).map((id) => this.files.get(id)!),
        links: [],
        labels: {},
        reactions: {},
        from: null,
        noSync: false,
        deleted: false,
        replyTo: null,
        by: { actor: 'vercel:user:mock-writer', principal: 'vercel:user:mock-writer', profile: null },
      };
      this.messages.set(message.id, message);
      if (this.outbound) this.matched(message, 'message.posted');
      return Response.json({ message }, { status: 201 });
    }
    const edit = path.match(/^\/messages\/([^/]+)\/edit$/);
    if (edit) {
      const message = this.messages.get(decodeURIComponent(edit[1]!));
      check(message, 'mock_native_edit_target_exists');
      const body = z.object({ text: z.string() }).parse(await request.json());
      message.text = body.text;
      this.matched(message, 'message.edited');
      return Response.json({ message });
    }
    if (path.startsWith('/messages/')) {
      const message = this.messages.get(decodeURIComponent(path.slice('/messages/'.length)));
      return message
        ? Response.json({ message, replies: [...this.messages.values()].filter((reply) => reply.re === message.id) })
        : refused(404, 'not_found');
    }
    throw new Error('unexpected_mock_gateway_route');
  };
}

class AcceptanceFailure extends Error {
  readonly code: string;

  constructor(code: string, options?: ErrorOptions) {
    super(code, options);
    this.code = code;
  }
}

function acceptanceFailure(error: unknown, code: string): AcceptanceFailure {
  return error instanceof AcceptanceFailure ? error : new AcceptanceFailure(code, { cause: error });
}

function check(condition: unknown, label: string): asserts condition {
  if (!condition) throw new AcceptanceFailure(label);
}

function disableNetwork() {
  let attempts = 0;
  const originals: { target: object; name: string; descriptor: PropertyDescriptor }[] = [];
  const refuse = () => {
    attempts++;
    throw new AcceptanceFailure('network_is_disabled');
  };
  const patch = (target: object, name: string, replacement: () => unknown = refuse) => {
    const descriptor = Object.getOwnPropertyDescriptor(target, name);
    if (!descriptor) return;
    originals.push({ target, name, descriptor });
    Object.defineProperty(target, name, { ...descriptor, value: replacement });
  };
  const restore = () => {
    for (const { target, name, descriptor } of originals.reverse()) Object.defineProperty(target, name, descriptor);
    syncBuiltinESMExports();
  };
  try {
    patch(globalThis, 'fetch', async () => refuse());
    for (const transport of [http, https]) {
      patch(transport, 'request');
      patch(transport, 'get');
    }
    patch(net, 'connect');
    patch(net, 'createConnection');
    patch(net.Socket.prototype, 'connect');
    patch(tls, 'connect');
    patch(dgram.Socket.prototype, 'connect');
    patch(dgram.Socket.prototype, 'send');
    const queries = [
      'lookup',
      'lookupService',
      'resolve',
      'resolve4',
      'resolve6',
      'resolveAny',
      'resolveCaa',
      'resolveCname',
      'resolveMx',
      'resolveNaptr',
      'resolveNs',
      'resolvePtr',
      'resolveSoa',
      'resolveSrv',
      'resolveTlsa',
      'resolveTxt',
      'reverse',
    ];
    for (const resolver of [dns, dns.promises, dns.Resolver.prototype, dns.promises.Resolver.prototype])
      for (const name of queries) patch(resolver, name);
    syncBuiltinESMExports();
  } catch (error) {
    restore();
    throw error;
  }
  return { attempts: () => attempts, restore };
}

function refused(status: number, code: string) {
  return Response.json({ error: { code, message: 'Mock gateway refused request' } }, { status });
}
function event(
  message: string,
  text: string,
  thread = '1730000000.000001',
  files?: ExternalFile[],
): InboxItem['event'] {
  return {
    kind: 'message',
    channel: `${key}:CMOCK`,
    thread: `${key}:CMOCK:${thread}`,
    subthread: null,
    message,
    isRoot: message === thread,
    text,
    context: null,
    author: actor,
    ...(files ? { files } : {}),
  };
}

async function fingerprints() {
  const entry = fileURLToPath(import.meta.resolve('@trogonai/board-hosting'));
  const digest = createHash('sha256');
  for (const file of (await readdir(dirname(entry))).filter((name) => name.endsWith('.js')).sort()) {
    digest
      .update(file)
      .update('\0')
      .update(await readFile(join(dirname(entry), file)));
  }
  const sdk = createRequire(import.meta.resolve('@vercel/board'));
  const version = z
    .object({ version: z.literal('0.57.0') })
    .parse(JSON.parse(await readFile(sdk.resolve('../package.json'), 'utf8'))).version;
  return {
    runnerSha256: hash(await readFile(fileURLToPath(import.meta.url))),
    hostingDistSha256: digest.digest('hex'),
    sdkVersion: version,
  };
}

async function slackRoundTrip(hosting: Hosting, assert: (condition: unknown, label: string) => void) {
  const [{ createSlackAdapter }, { slack }, { ConsoleLogger }] = await Promise.all([
    import('@chat-adapter/slack'),
    import('@vercel/board/sync-slack'),
    import('chat'),
  ]);
  const journal = new MockGateway(hosting);
  const calls: { method: string; options: Record<string, unknown> }[] = [];
  const uploads: Uint8Array[] = [];
  const signingKey = 'mock-only-slack-signing-key';
  const api =
    (method: string) =>
    async (given: unknown = {}) => {
      const options = z.record(z.string(), z.unknown()).parse(given);
      calls.push({ method, options });
      switch (method) {
        case 'auth.test':
          return {
            ok: true,
            user_id: 'UBOT',
            bot_id: 'BBOT',
            team_id: 'TMOCK',
            url: 'https://mock.slack.invalid',
            response_metadata: { scopes: ['chat:write', 'files:read', 'files:write'] },
          };
        case 'users.info':
          return {
            ok: true,
            user: {
              id: 'UMOCK',
              name: 'mock-user',
              real_name: 'Mock User',
              is_bot: false,
              profile: { display_name: 'Mock User', real_name: 'Mock User' },
            },
          };
        case 'conversations.info':
          return { ok: true, channel: { id: 'CMOCK', name: channel, is_member: true, is_im: false } };
        case 'conversations.list':
          return { ok: true, channels: [{ id: 'CMOCK', name: channel, is_member: true }] };
        case 'conversations.history':
        case 'conversations.replies':
          return {
            ok: true,
            messages: [{ ts: options.ts ?? '1730000000.000011', text: 'From real Slack adapter', user: 'UMOCK' }],
            has_more: false,
          };
        case 'chat.getPermalink':
          return { ok: true, permalink: 'https://mock.slack.invalid/archives/CMOCK/p1730000000000011' };
        case 'chat.postMessage':
          return {
            ok: true,
            channel: 'CMOCK',
            ts: `1730000001.${String(calls.length).padStart(6, '0')}`,
            message: { text: options.text },
          };
        case 'chat.update':
        case 'chat.delete':
          return { ok: true, channel: 'CMOCK', ts: options.ts };
        case 'files.info':
          return {
            ok: true,
            file: {
              id: 'FMOCK',
              name: 'slack.txt',
              mimetype: 'text/plain',
              size: fileBytes.length,
              url_private: 'https://files.mock.invalid/file',
              url_private_download: 'https://files.mock.invalid/file',
              shares: { public: { CMOCK: [{ ts: '1730000000.000011' }] } },
            },
          };
        case 'files.getUploadURLExternal':
          return { ok: true, file_id: 'FOUT', upload_url: 'https://files.mock.invalid/upload' };
        case 'files.completeUploadExternal':
          return { ok: true, files: [{ id: 'FOUT', shares: { public: { CMOCK: [{ ts: '1730000001.000011' }] } } }] };
        case 'files.uploadV2': {
          const candidates = Array.isArray(options.file_uploads) ? options.file_uploads : [options];
          for (const candidate of candidates) {
            const file = z.object({ file: z.instanceof(Uint8Array) }).parse(candidate);
            uploads.push(file.file.slice());
          }
          return { ok: true, files: [{ id: 'FOUT', files: [{ id: 'FOUT' }] }] };
        }
        default:
          throw new Error(`unexpected_mock_slack_api_${method.replace(/[^a-z0-9]/gi, '_').toLowerCase()}`);
      }
    };
  const dependency = createRequire(import.meta.resolve('@chat-adapter/slack'));
  const { WebClient } = await import(pathToFileURL(dependency.resolve('@slack/web-api')).href);
  const originalCall = WebClient.prototype.apiCall;
  const originalUpload = WebClient.prototype.filesUploadV2;
  WebClient.prototype.apiCall = function (method: string, options: unknown) {
    return api(method)(options);
  };
  WebClient.prototype.filesUploadV2 = api('files.uploadV2');
  try {
    const adapter = createSlackAdapter({
      logger: new ConsoleLogger('silent'),
      botToken: 'mock-only-slack-bot-token',
      signingSecret: signingKey,
      webClientOptions: { retryConfig: { retries: 0 }, timeout: 1000 },
      fetch: async (input, init) => {
        const request = new Request(input, init);
        check(new URL(request.url).hostname === 'files.mock.invalid', 'slack_file_transport_is_mock');
        if (request.method === 'POST') uploads.push(new Uint8Array(await request.arrayBuffer()));
        return new Response(request.method === 'POST' ? '' : fileBytes);
      },
    });
    const client = adapter.webClient;
    Object.assign(client.auth, { test: api('auth.test') });
    Object.assign(client.users, { info: api('users.info') });
    Object.assign(client.conversations, {
      info: api('conversations.info'),
      list: api('conversations.list'),
      history: api('conversations.history'),
      replies: api('conversations.replies'),
    });
    Object.assign(client.chat, {
      postMessage: api('chat.postMessage'),
      update: api('chat.update'),
      delete: api('chat.delete'),
      getPermalink: api('chat.getPermalink'),
    });
    Object.assign(client.files, {
      info: api('files.info'),
      getUploadURLExternal: api('files.getUploadURLExternal'),
      completeUploadExternal: api('files.completeUploadExternal'),
      uploadV2: api('files.uploadV2'),
    });
    const providerClient: SlackClient = {
      conversations: client.conversations,
      users: client.users,
      chat: {
        postMessage: async (options) => z.object({ ts: z.string() }).parse(await api('chat.postMessage')(options)),
        update: api('chat.update'),
        getPermalink: async (options) =>
          z.object({ permalink: z.string() }).parse(await api('chat.getPermalink')(options)),
      },
      auth: client.auth,
      files: {
        delete: client.files.delete,
        info: client.files.info,
        uploadV2: async (options) =>
          z
            .object({ files: z.array(z.object({ files: z.array(z.object({ id: z.string() })) })) })
            .parse(await client.files.uploadV2(options)),
      },
    };
    const outboundFailures: AcceptanceFailure[] = [];
    const provider = slack({ adapter, client: async () => providerClient }, async (sync) => {
      if (sync.direction === 'in') await sync.import(channel);
      else
        try {
          await sync.deliver({ render: ({ message }) => message.text });
        } catch (error) {
          outboundFailures.push(acceptanceFailure(error, 'stock_slack_outbound_failed'));
          throw error;
        }
    });
    const mounted = hosting.trogonBoard({
      url: app,
      basePath: '/api/board',
      sync: { [key]: provider },
      authenticate: ({ credential }) =>
        credential === 'mock-person' ? { id: 'vercel:user:mock-writer', kind: 'person', handle: 'mock-writer' } : null,
      gateway: {
        url: gateway,
        credentialFor: () => 'mock-person',
        selfCredential: () => 'mock-connector',
        trust: {
          grants: async () => [
            { id: 'mock-grant', principals: [{ kind: 'user', userId: 'mock-writer' }], can: { '*': 'all' } },
          ],
        },
        fetch: journal.fetch,
      },
    });
    const raw = JSON.stringify({
      type: 'event_callback',
      team_id: 'TMOCK',
      api_app_id: 'AMOCK',
      event_id: 'EvMOCK',
      event_time: 1730000000,
      authorizations: [{ team_id: 'TMOCK', user_id: 'UBOT', is_bot: true }],
      event: {
        type: 'message',
        channel: 'CMOCK',
        channel_type: 'channel',
        user: 'UMOCK',
        ts: '1730000000.000011',
        text: 'From real Slack adapter',
      },
    });
    const timestamp = String(Math.floor(Date.now() / 1000));
    const signature = `v0=${createHmac('sha256', signingKey).update(`v0:${timestamp}:${raw}`).digest('hex')}`;
    const request = (signed: boolean) =>
      new Request('https://mock.slack.invalid/events', {
        method: 'POST',
        headers: {
          'content-type': 'application/json',
          'x-slack-request-timestamp': timestamp,
          'x-slack-signature': signed ? signature : 'v0=invalid',
        },
        body: raw,
      });
    let normalized = 0;
    const emit: Parameters<typeof provider.receive>[2] = async (received) => {
      normalized++;
      journal.enqueue(received.dedupe, received.event);
    };
    assert(
      (await provider.receive(key, request(false), emit)).status === 401,
      'real_slack_adapter_refused_bad_signature',
    );
    assert((await provider.receive(key, request(true), emit)).ok, 'real_slack_adapter_accepted_signed_mock_webhook');
    assert(normalized === 1, 'stock_slack_provider_normalized_message');
    await mounted.backend.runWatchers();
    const root = journal.threads.get(`${key}:CMOCK:1730000000.000011`);
    assert(
      root !== undefined && journal.messages.get(root)?.text.includes('From real Slack adapter'),
      'normalized_slack_message_reached_actual_worker',
    );
    await provider.receive(key, request(true), emit);
    assert(normalized === 1, 'real_chat_sdk_deduplicated_provider_redelivery');
    journal.outbound = true;
    const post = async (body: object) =>
      mounted.POST(
        new Request(`${app}/messages`, {
          method: 'POST',
          headers: { authorization: 'Bearer mock-person', 'content-type': 'application/json' },
          body: JSON.stringify(body),
        }),
      );
    const posted = await post({ re: root, text: 'Board reply through real Slack provider' });
    assert(posted.ok, 'actual_mount_created_outbound_reply');
    const message = z.object({ message: z.object({ id: z.string() }) }).parse(await posted.json()).message.id;
    const beforeActors = journal.routeCounts.get('/actors') ?? 0;
    const beforeLookups = journal.syncLookups.length;
    assert(journal.matches.length === 1, 'mock_gateway_queued_outbound_match');
    assert((await mounted.backend.runWatchers()) === 1, 'actual_worker_consumed_outbound_match');
    assert(
      journal.outgoingAcks.length === 1 && !journal.outgoingAcks[0]?.skip,
      'actual_worker_did_not_skip_outbound_match',
    );
    assert(journal.messages.get(message)?.re === root, 'mock_outbound_reply_has_native_root');
    assert(
      [...journal.routeCounts.keys()].some((path) => path.startsWith('/sync/threads/')),
      'actual_outbound_engine_read_sync_thread',
    );
    assert(journal.outgoingAcks[0]?.error === false, 'actual_outbound_engine_returned_without_error');
    assert(journal.syncLookups.length > beforeLookups, 'outbound_engine_looked_up_current_thread');
    assert(
      journal.syncLookups.at(-1)?.exists && journal.syncLookups.at(-1)?.targets === 1,
      'outbound_engine_found_native_thread_and_target',
    );
    assert((journal.routeCounts.get('/actors') ?? 0) > beforeActors, 'outbound_engine_resolved_authors');
    if (outboundFailures.length) throw outboundFailures[0];
    assert(
      calls.some(({ method }) => method === 'chat.postMessage'),
      'actual_slack_provider_called_chat_post_message',
    );
    assert(
      calls.some(
        ({ method, options }) =>
          method === 'chat.postMessage' && JSON.stringify(options).includes('Board reply through real Slack provider'),
      ),
      'actual_worker_delivered_to_mock_slack_api',
    );
    assert(
      journal.outgoingAcks.some((ack) => ack.message === message && !ack.error && !ack.skip && ack.receiptAtAck),
      'outbound_receipt_committed_before_successful_ack',
    );
    const edited = await mounted.POST(
      new Request(`${app}/messages/${message}/edit`, {
        method: 'POST',
        headers: { authorization: 'Bearer mock-person', 'content-type': 'application/json' },
        body: JSON.stringify({ text: 'Board edit through real Slack provider' }),
      }),
    );
    assert(edited.ok, 'actual_mount_created_outbound_edit');
    await mounted.backend.runWatchers();
    assert(
      calls.some(
        ({ method, options }) =>
          method === 'chat.update' && JSON.stringify(options).includes('Board edit through real Slack provider'),
      ),
      'actual_sdk_delivered_edit_to_mock_slack_api',
    );
    const uploaded = await mounted.POST(
      new Request(`${app}/attachments?name=outbound.txt`, {
        method: 'POST',
        headers: {
          authorization: 'Bearer mock-person',
          'content-type': 'text/plain',
          'x-board-filename': 'outbound.txt',
        },
        body: fileBytes,
      }),
    );
    assert(uploaded.ok, 'actual_mount_uploaded_outbound_file');
    const attachment = z.object({ attachment: z.object({ id: z.string() }) }).parse(await uploaded.json())
      .attachment.id;
    const filePosted = await post({
      re: root,
      text: 'Board file through real Slack provider',
      attachments: [attachment],
    });
    assert(filePosted.ok, 'actual_mount_posted_outbound_attachment');
    const fileMessage = z.object({ message: z.object({ id: z.string() }) }).parse(await filePosted.json()).message.id;
    await mounted.backend.runWatchers();
    assert(
      uploads.some((bytes) => hash(bytes) === hash(fileBytes)),
      'actual_slack_file_delivery_preserved_bytes',
    );
    const copy = z
      .object({ thread: z.string(), message: z.string(), files: z.array(z.string()) })
      .parse(journal.receipts.get(fileMessage)?.[`${key}:CMOCK:1730000000.000011`]);
    assert(copy.files.includes('FOUT'), 'file_receipt_retained_delivery_identity');
    const fileEdited = await mounted.POST(
      new Request(`${app}/messages/${fileMessage}/edit`, {
        method: 'POST',
        headers: { authorization: 'Bearer mock-person', 'content-type': 'application/json' },
        body: JSON.stringify({ text: 'Board file edit through real Slack provider' }),
      }),
    );
    assert(fileEdited.ok, 'actual_mount_created_file_message_edit');
    await mounted.backend.runWatchers();
    assert(
      calls.some(
        ({ method, options }) =>
          method === 'chat.update' &&
          options.ts === copy.message &&
          JSON.stringify(options).includes('Board file edit through real Slack provider'),
      ),
      'file_message_edit_reused_existing_slack_copy',
    );
    assert(
      journal.outgoingAcks.every(({ error }) => !error),
      'every_outbound_callback_was_acknowledged_without_error',
    );
  } finally {
    WebClient.prototype.apiCall = originalCall;
    WebClient.prototype.filesUploadV2 = originalUpload;
  }
}

let acceptanceQueue: Promise<void> = Promise.resolve();

export async function runAcceptance(input: z.input<typeof acceptanceInputSchema>): Promise<AcceptanceReport> {
  const settings = acceptanceInputSchema.parse(input);
  const previous = acceptanceQueue;
  let release!: () => void;
  acceptanceQueue = new Promise<void>((resolve) => {
    release = resolve;
  });
  await previous;
  try {
    return await runIsolatedAcceptance(settings);
  } finally {
    release();
  }
}

async function runIsolatedAcceptance(settings: z.infer<typeof acceptanceInputSchema>): Promise<AcceptanceReport> {
  const network = disableNetwork();
  try {
    const { envelope, SyncProvider } = await import('@vercel/board/sync');
    const hosting = (await import(import.meta.resolve('@trogonai/board-hosting'))) as Hosting;
    const state = new MockGateway(hosting);
    const scenarios: z.infer<typeof scenarioSchema>[] = [];
    class MockProvider extends SyncProvider {
      constructor(sync: SyncFn) {
        super({ platform: 'slack' }, sync);
      }
      async receive(): Promise<never> {
        throw new Error('mock_provider_has_no_webhook');
      }
      async resolveChannel(value: string) {
        return value;
      }
      async resolveTarget(): Promise<never> {
        throw new Error('mock_provider_has_no_target_lookup');
      }
      async post(): Promise<never> {
        throw new Error('mock_provider_has_no_delivery');
      }
      async fetchFile() {
        return fileBytes.slice();
      }
      event({ id, key: syncKey, event: received, raw }: SyncContext) {
        return envelope(this.platform, syncKey, received, raw, id);
      }
    }

    const retry = new Set<string>();
    let callbacks = 0;
    const createWorker = () =>
      hosting.trogonBoard({
        url: app,
        basePath: '/api/board',
        authenticate: ({ credential }) =>
          credential === 'mock-person'
            ? { id: 'vercel:user:mock-writer', kind: 'person', handle: 'mock-writer' }
            : null,
        gateway: {
          url: gateway,
          credentialFor: () => 'mock-person',
          selfCredential: () => 'mock-connector',
          trust: {
            grants: async () => [
              { id: 'mock-grant', principals: [{ kind: 'user', userId: 'mock-writer' }], can: { '*': 'all' } },
            ],
          },
          fetch: state.fetch,
        },
        sync: {
          [key]: new MockProvider(async (sync) => {
            if (sync.direction !== 'in') return;
            callbacks++;
            const imported = await sync.import(channel);
            check(imported.message !== null, 'sdk_callback_import_completed');
            if (sync.event.id === 'retry' && !retry.has(sync.event.id)) {
              retry.add(sync.event.id);
              throw new Error('injected_callback_failure_after_import');
            }
          }),
        },
      });
    let worker = createWorker();
    const scenario = async (
      id: (typeof scenarioIds)[number],
      run: (assert: (condition: unknown, label: string) => void) => Promise<void>,
    ) => {
      const assertions: string[] = [];
      try {
        await run((condition, label) => {
          check(condition, label);
          assertions.push(label);
        });
        scenarios.push({ id, status: 'passed', assertions });
      } catch (error) {
        const code = acceptanceFailure(error, 'scenario_failed').code;
        scenarios.push({ id, status: 'failed', assertions, failure: code });
      }
    };
    const post = (credential: string) =>
      worker.POST(
        new Request(`${app}/messages`, {
          method: 'POST',
          headers: { authorization: `Bearer ${credential}`, 'content-type': 'application/json' },
          body: JSON.stringify({ channel, text: 'Mounted Board post' }),
        }),
      );
    await scenario('mounted_authentication', async (assert) => {
      assert((await post('invalid-mock')).status === 401, 'bad_mock_credential_refused');
      assert((await post('mock-person')).ok, 'verified_mock_person_can_post');
    });
    await scenario('slack_post', async (assert) => {
      state.enqueue('root', event('1730000000.000001', 'Slack root'));
      assert((await worker.backend.runWatchers()) === 1, 'actual_worker_processed_root');
      assert(
        state.messages.get(state.threads.get(`${key}:CMOCK:1730000000.000001`) ?? '')?.text === 'Slack root',
        'simulated_gateway_contains_import',
      );
      assert(state.imports.at(-1)?.id === 'root', 'actual_adapter_forwarded_inbox_proof');
    });
    await scenario('slack_edit', async (assert) => {
      state.enqueue('edit', {
        kind: 'edited',
        channel: `${key}:CMOCK`,
        thread: `${key}:CMOCK:1730000000.000001`,
        subthread: null,
        message: '1730000000.000001',
        text: 'Edited Slack root',
        author: actor,
      });
      await worker.backend.runWatchers();
      assert(
        state.messages.get(state.threads.get(`${key}:CMOCK:1730000000.000001`) ?? '')?.text === 'Edited Slack root',
        'actual_sdk_imported_edit',
      );
      assert(state.inbox.get('edit')?.settled, 'successful_edit_acknowledged');
    });
    await scenario('slack_reply', async (assert) => {
      state.enqueue('reply', event('1730000000.000002', 'Slack reply'));
      await worker.backend.runWatchers();
      const id = state.externalMessages.get(`${key}:CMOCK:1730000000.000001|1730000000.000002`);
      assert(
        state.messages.get(id ?? '')?.re === state.threads.get(`${key}:CMOCK:1730000000.000001`),
        'actual_sdk_kept_reply_thread',
      );
    });
    await scenario('file_bytes', async (assert) => {
      state.enqueue(
        'file',
        event('1730000000.000003', 'Slack file', '1730000000.000003', [
          { type: 'file', name: 'acceptance.txt', mimeType: 'text/plain', size: fileBytes.length },
        ]),
      );
      await worker.backend.runWatchers();
      const attachment = [...state.files.values()][0];
      check(attachment !== undefined, 'sdk_uploaded_attachment');
      const found = await worker.GET(
        new Request(`${app}/attachments/${attachment.id}`, { headers: { authorization: 'Bearer mock-person' } }),
      );
      assert(
        found.ok && hash(new Uint8Array(await found.arrayBuffer())) === hash(fileBytes),
        'actual_blob_adapter_roundtrip_preserved_bytes',
      );
      assert(state.inbox.get('file')?.settled, 'file_import_acknowledged');
    });
    const beforeRetry = state.messages.size;
    await scenario('retry_after_import', async (assert) => {
      state.enqueue('retry', event('1730000000.000004', 'Retry once', '1730000000.000004'));
      await worker.backend.runWatchers();
      assert(state.inbox.get('retry')?.failures === 1, 'injected_failure_was_observed');
      assert(!state.inbox.get('retry')?.settled, 'failed_callback_was_not_acknowledged');
      assert(state.messages.size === beforeRetry + 1, 'failure_happened_after_simulated_commit');
    });
    await scenario('recreated_worker', async (assert) => {
      worker = createWorker();
      await worker.backend.runWatchers();
      assert(state.inbox.get('retry')?.settled, 'new_actual_worker_settled_retry');
      assert(state.messages.size === beforeRetry + 1, 'simulated_gateway_journal_deduplicated_replay');
      assert((await worker.backend.runWatchers()) === 0, 'settled_inbox_stays_empty_in_mock_journal');
    });
    await scenario('duplicate_delivery', async (assert) => {
      const before = callbacks;
      state.enqueue('retry', event('1730000000.000004', 'Retry once', '1730000000.000004'));
      assert(
        (await worker.backend.runWatchers()) === 0 && callbacks === before,
        'duplicate_mock_delivery_did_not_rerun_callback',
      );
    });
    await scenario('current_grant_revocation', async (assert) => {
      state.enqueue('revoked', event('1730000000.000005', 'Refused', '1730000000.000005'));
      const before = callbacks;
      state.allowConnector = false;
      let refused = false;
      try {
        await worker.backend.runWatchers();
      } catch (error) {
        refused = typeof error === 'object' && error !== null && 'status' in error && error.status === 403;
      }
      assert(
        refused && callbacks === before && !state.inbox.get('revoked')?.settled,
        'revoked_mock_connector_cannot_lease_or_import',
      );
      state.allowPerson = false;
      assert((await post('mock-person')).status === 403, 'current_mock_person_grant_refused');
    });
    await scenario('slack_provider_normalization', async (assert) => {
      await slackRoundTrip(hosting, assert);
    });
    await scenario('network_boundary', async (assert) => {
      assert(network.attempts() === 0, 'no_network_fetch_was_attempted');
    });
    return acceptanceReportSchema.parse({
      schemaVersion: 1,
      mode: 'mock',
      profile: 'offline',
      status: scenarios.every(({ status }) => status === 'passed') ? 'passed' : 'failed',
      source: settings.source,
      sourceVerification: 'caller_supplied_build_metadata',
      fingerprints: await fingerprints(),
      actual: [
        'compiled_trogonBoard_exports',
        'pinned_board_sdk',
        'sdk_sync_hooks',
        'mounted_http_router',
        'backend_runWatchers',
        'trogonAiBlob_adapter',
        'stock_SlackProvider_and_Chat_SDK_adapter',
      ],
      simulated: [
        'Board_gateway',
        'JetStream_journal',
        'SpiceDB_grants',
        'OIDC_identity_verification',
        'Slack_Web_API_and_file_transport',
        'next_nats_blob_client',
      ],
      scenarios,
    });
  } finally {
    network.restore();
  }
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  try {
    const { values } = parseArgs({
      options: {
        report: { type: 'string' },
        'source-revision': { type: 'string' },
        'source-dirty': { type: 'string' },
      },
    });
    const dirty = z.enum(['true', 'false']).parse(values['source-dirty']);
    const report = await runAcceptance({
      source: { revision: z.string().parse(values['source-revision']), dirty: dirty === 'true' },
    });
    const output = JSON.stringify(report, null, 2) + '\n';
    if (values.report) await writeFile(values.report, output);
    else process.stdout.write(output);
    if (report.status !== 'passed') process.exitCode = 1;
  } catch {
    process.stderr.write('Board mock acceptance input or execution failed\n');
    process.exitCode = 1;
  }
}
