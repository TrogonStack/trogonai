import { createHash } from 'node:crypto';
import { readFileSync } from 'node:fs';
import type { IncomingMessage } from 'node:http';

import { fromBinary, toBinary, type DescMessage, type MessageShape } from '@bufbuild/protobuf';
import { anyIs, anyUnpack } from '@bufbuild/protobuf/wkt';
import {
  connect,
  credsAuthenticator,
  headers as natsHeaders,
  Match,
  type NatsConnection,
} from '@nats-io/transport-node';
import { ErrorInfoSchema, StatusSchema } from '@trogonai/proto';

import { protobufContentType, rpcCode, type BridgeError, type BridgeIdentitySource } from '../lib/service-bridge';
import type { ConsoleRequest, ConsoleResponse } from './console-http';
import { isLocalRequest } from './llm-gateway';

/*
 * What every console service bridge shares: it relays a browser's protobuf
 * messages to a service's NATS request/reply endpoints.
 *
 * A service takes the caller from the subject, so a bridge is the only place a
 * principal is named, and it is never named by the browser. The principal is
 * the person signed in to the Console relay: each request forwards only the
 * relay's session cookie to its `POST /auth/session`, which answers who the
 * cookie belongs to, and nothing is cached so a sign-out takes effect on the
 * next request. A request with no signed-in person is refused with 401 before
 * anything reaches NATS. A `*_PRINCIPAL_ID` setting names a fixed person
 * instead, and cannot be combined with the session lookup. On the Vite dev
 * server that is an override with nobody signed in. A host that signs in one
 * known person passes a guard that checks the session of every request.
 *
 * Messages are decoded with the generated schemas and encoded again without
 * unknown fields, so each side receives only the fields this console knows. A
 * bridge never logs a request.
 */

const DEFAULT_TIMEOUT_MS = 10_000;
const SERVICE_ERROR_CODE_HEADER = 'Nats-Service-Error-Code';
/** The Console relay's session cookie. Only this cookie is ever forwarded. */
const SESSION_COOKIE = '__Host-trogon_console';
const SESSION_PATH = '/auth/session';

export interface ServiceBridgeConfig {
  readonly natsUrl: string;
  readonly natsCredsFile?: string;
  /** The Console relay's origin, whose `/auth/session` names the signed-in person. */
  readonly sessionUrl?: string;
  /** Act as this person whoever sent the request. The host's guard decides who may send one. */
  readonly principalOverride?: string;
  readonly timeoutMs: number;
}

/** What the service answered: protobuf bytes, or a micro error code with a `google.rpc.Status` body. */
export interface ServiceReply {
  readonly data: Uint8Array;
  readonly errorCode?: string;
}

/** The person a request acts as: `subject` is the principal token the service sees in the NATS subject. */
export interface SignedInPerson {
  readonly principalId: string;
  readonly subject: string;
  readonly source: BridgeIdentitySource;
}

/** Resolves the person behind a browser request, or nothing when nobody is signed in. Throws when it cannot tell. */
export type SessionLookup = (headers: IncomingMessage['headers']) => Promise<SignedInPerson | undefined>;

export type ServiceRequest = (subject: string, payload: Uint8Array, timeoutMs: number) => Promise<ServiceReply>;

/** The part of a NATS connection the bridge uses. */
export type NatsRequester = Pick<NatsConnection, 'request'>;

/**
 * Reads the settings every bridge has, each named `{prefix}_...`. Returns
 * nothing while the NATS URL is unset, which leaves the bridge off.
 */
export function serviceBridgeConfigFromEnv(env: NodeJS.ProcessEnv, prefix: string): ServiceBridgeConfig | undefined {
  const natsUrl = env[`${prefix}_NATS_URL`]?.trim();
  if (!natsUrl) return undefined;
  const principalOverride = env[`${prefix}_PRINCIPAL_ID`]?.trim();
  const sessionUrl = env[`${prefix}_SESSION_URL`]?.trim();
  if (principalOverride && sessionUrl) {
    throw new Error(`${prefix}_PRINCIPAL_ID is a local-dev override and cannot be combined with ${prefix}_SESSION_URL`);
  }
  if (!principalOverride && !sessionUrl) {
    throw new Error(
      `${prefix}_SESSION_URL must name the Console relay that signs people in (or set ${prefix}_PRINCIPAL_ID for local development)`,
    );
  }
  if (sessionUrl) {
    let url: URL;
    try {
      url = new URL(sessionUrl);
    } catch {
      throw new Error(`${prefix}_SESSION_URL must be an absolute URL`);
    }
    if (url.origin === 'null' || url.pathname !== '/' || url.search !== '' || url.hash !== '') {
      throw new Error(`${prefix}_SESSION_URL must be an origin without a path`);
    }
  }
  const timeout = env[`${prefix}_TIMEOUT_MS`]?.trim();
  const timeoutMs = timeout === undefined || timeout === '' ? DEFAULT_TIMEOUT_MS : Number(timeout);
  if (!Number.isInteger(timeoutMs) || timeoutMs < 1 || timeoutMs > 120_000) {
    throw new Error(`${prefix}_TIMEOUT_MS must be an integer between 1 and 120000`);
  }
  const creds = env[`${prefix}_NATS_CREDS`]?.trim();
  return {
    natsUrl,
    ...(creds ? { natsCredsFile: creds } : {}),
    ...(sessionUrl ? { sessionUrl: new URL(sessionUrl).origin } : {}),
    ...(principalOverride ? { principalOverride } : {}),
    timeoutMs,
  };
}

/*
 * The subject form of a principal id (ADR 0082): a graphic ASCII id of at most
 * 64 characters without `.`, `*`, `>` or a leading `~` is used as is, anything
 * else becomes `~` and the base64url SHA-256 of the id.
 */
export function subjectPrincipalToken(id: string): string {
  const verbatim = id.length >= 1 && id.length <= 64 && !id.startsWith('~') && /^[!-~]+$/.test(id) && !/[.*>]/.test(id);
  return verbatim ? id : '~' + createHash('sha256').update(id, 'utf8').digest('base64url');
}

/** The value of the Console session cookie in a `Cookie` header, or nothing. Any other cookie is dropped. */
function sessionCookie(header: string | undefined): string | undefined {
  const matches = (header ?? '')
    .split(';')
    .map((pair) => pair.trim())
    .filter((pair) => pair.startsWith(SESSION_COOKIE + '='));
  return matches.length === 1 ? matches[0] : undefined;
}

function isSignedInBody(value: unknown): value is { principalId: string; subject: string } {
  if (typeof value !== 'object' || value === null) return false;
  const { principalId, subject } = value as Record<string, unknown>;
  return typeof principalId === 'string' && principalId !== '' && typeof subject === 'string' && subject !== '';
}

/**
 * Asks the Console relay who owns the browser's session cookie. The relay
 * requires a same-origin `Origin` header, which the bridge sets to the relay's
 * own origin. A 401 means signed out; anything else unexpected is an error, so
 * a broken relay never reads as "signed out" or, worse, as somebody.
 */
export function relaySessionLookup(
  sessionUrl: string,
  fetcher: typeof fetch = fetch,
  timeoutMs = DEFAULT_TIMEOUT_MS,
): SessionLookup {
  const origin = new URL(sessionUrl).origin;
  return async (headers) => {
    const cookie = sessionCookie(headers.cookie);
    if (cookie === undefined) return undefined;
    const response = await fetcher(origin + SESSION_PATH, {
      method: 'POST',
      headers: { Cookie: cookie, Origin: origin, Accept: 'application/json' },
      redirect: 'manual',
      signal: AbortSignal.timeout(timeoutMs),
    });
    if (response.status === 401) return undefined;
    if (!response.ok) throw new Error('The Console relay refused the session lookup.');
    const body: unknown = await response.json().catch(() => undefined);
    if (!isSignedInBody(body)) throw new Error('The Console relay sent an unreadable session.');
    return { principalId: body.principalId, subject: body.subject, source: 'session' };
  };
}

/** A requester over an open connection. It sends the protobuf content type the service expects. */
export function natsServiceRequest(connection: NatsRequester): ServiceRequest {
  return async (subject, payload, timeoutMs) => {
    const headers = natsHeaders();
    headers.set('Content-Type', protobufContentType);
    const reply = await connection.request(subject, payload, { timeout: timeoutMs, headers });
    const errorCode = reply.headers?.get(SERVICE_ERROR_CODE_HEADER, Match.IgnoreCase);
    return { data: reply.data, ...(errorCode ? { errorCode } : {}) };
  };
}

/** Connects on first use and again after the connection closes. */
export function connectedServiceRequest(
  config: ServiceBridgeConfig,
  name: string,
): { request: ServiceRequest; close(): void } {
  let connecting: Promise<NatsConnection> | undefined;
  const open = () => {
    connecting ??= connect({
      servers: config.natsUrl,
      name,
      ...(config.natsCredsFile ? { authenticator: credsAuthenticator(readFileSync(config.natsCredsFile)) } : {}),
    }).then(
      (connection) => {
        void connection.closed().then(() => {
          connecting = undefined;
        });
        return connection;
      },
      (error: unknown) => {
        connecting = undefined;
        throw error;
      },
    );
    return connecting;
  };
  return {
    request: async (subject, payload, timeoutMs) => natsServiceRequest(await open())(subject, payload, timeoutMs),
    close: () => {
      void connecting?.then((connection) => connection.close()).catch(() => undefined);
    },
  };
}

function httpStatus(code: number): number {
  switch (code) {
    case rpcCode.invalidArgument:
      return 400;
    case rpcCode.notFound:
      return 404;
    case rpcCode.unauthenticated:
      return 401;
    case rpcCode.permissionDenied:
      return 403;
    case rpcCode.resourceExhausted:
      return 429;
    case rpcCode.failedPrecondition:
      return 409;
    case rpcCode.deadlineExceeded:
      return 504;
    case rpcCode.unavailable:
      return 503;
    default:
      return 500;
  }
}

/** A failure the browser can act on. Its message never repeats a request or a connection detail. */
export class BridgeFailure extends Error {
  constructor(readonly failure: BridgeError) {
    super(failure.message);
  }
}

const unavailable = (message: string) =>
  new BridgeFailure({ code: rpcCode.unavailable, reason: 'SERVICE_UNAVAILABLE', message });

function statusToFailure(data: Uint8Array, service: string): BridgeError {
  try {
    const status = fromBinary(StatusSchema, data, { readUnknownFields: false });
    const detail = status.details.find((any) => anyIs(any, ErrorInfoSchema));
    const info = detail ? anyUnpack(detail, ErrorInfoSchema) : undefined;
    return {
      code: status.code,
      reason: (info && 'reason' in info ? info.reason : '') || 'UNSPECIFIED',
      message: status.message,
    };
  } catch {
    return { code: rpcCode.internal, reason: 'MALFORMED_REPLY', message: `${service} sent an unreadable error.` };
  }
}

async function readBody(req: ConsoleRequest, maxBytes: number): Promise<Buffer | undefined> {
  const chunks: Buffer[] = [];
  let size = 0;
  // Destroying the request on an early exit would also take down an HTTP/2 stream before it carries the 413.
  for await (const chunk of req.iterator({ destroyOnReturn: false })) {
    const buffer = chunk as Buffer;
    size += buffer.length;
    if (size > maxBytes) break;
    chunks.push(buffer);
  }
  if (size <= maxBytes) return Buffer.concat(chunks);
  // Discard the rest. An HTTP/1.1 client still sending into a stalled socket can be cut off before it reads the 413.
  req.resume();
  return undefined;
}

function sendJson(res: ConsoleResponse, status: number, body: unknown) {
  res.writeHead(status, { 'Content-Type': 'application/json', 'Cache-Control': 'no-store' }).end(JSON.stringify(body));
}

function sendFailure(res: ConsoleResponse, error: unknown) {
  const failure: BridgeError =
    error instanceof BridgeFailure
      ? error.failure
      : { code: rpcCode.internal, reason: 'INTERNAL', message: 'The bridge failed.' };
  sendJson(res, httpStatus(failure.code), { error: failure });
}

/** One service method the browser can reach with a POST. */
export interface BridgeRoute<I extends DescMessage = DescMessage, O extends DescMessage = DescMessage> {
  /** The NATS subject for this caller. */
  readonly subject: (person: SignedInPerson) => string;
  readonly input: I;
  readonly output: O;
  /** Checks a decoded request. Throws a `BridgeFailure` to refuse it, or returns what to send instead. */
  readonly admit?: (message: MessageShape<I>) => MessageShape<I>;
}

/** Keeps a route's message types together where it is declared. */
export function bridgeRoute<I extends DescMessage, O extends DescMessage>(route: BridgeRoute<I, O>): BridgeRoute {
  return route as unknown as BridgeRoute;
}

/**
 * Decides whether a request may use the bridge, before anything is read from it. `false` answers a bare 403, and a
 * `BridgeError` answers that error, which the browser can explain.
 */
export type BridgeGuard = (req: ConsoleRequest) => boolean | BridgeError | Promise<boolean | BridgeError>;

/** What the server that hosts a bridge decides. The defaults suit the Vite dev server. */
export interface BridgeHost {
  /** Defaults to a loopback peer that names this very listener and is not another site. */
  readonly guard?: BridgeGuard;
  /** How the browser describes a configured `*_PRINCIPAL_ID`. Defaults to `local-override`. */
  readonly principalSource?: BridgeIdentitySource;
}

export interface ServiceBridgeOptions<C extends ServiceBridgeConfig> {
  /** The same-origin path the bridge answers under. */
  readonly path: string;
  readonly config: C | undefined;
  readonly connectionName: string;
  readonly maxBodyBytes: number;
  readonly wording: {
    /** Starts a sentence, as in `The Agent Vault service`. */
    readonly service: string;
    readonly signedOut: string;
    readonly unconfigured: string;
    readonly invalidRequest: string;
  };
  /** The body of `GET {path}/identity`. */
  readonly identity: (person: SignedInPerson, config: C) => unknown;
  /** Keyed by the path after `path`, such as `/query`. */
  readonly routes: Readonly<Record<string, BridgeRoute>>;
  readonly service?: ServiceRequest;
  readonly lookup?: SessionLookup;
  readonly host?: BridgeHost;
}

export interface ServiceBridge {
  readonly middleware: (req: ConsoleRequest, res: ConsoleResponse, next: () => void) => void;
  close(): void;
}

/**
 * Connect-style middleware for one service. Without a configuration it answers
 * 503 so the browser reports a missing service instead of a missing route.
 */
export function serviceBridge<C extends ServiceBridgeConfig>(options: ServiceBridgeOptions<C>): ServiceBridge {
  const { path, config, wording, lookup } = options;
  const owned = config && !options.service ? connectedServiceRequest(config, options.connectionName) : undefined;
  const request = options.service ?? owned?.request;
  const override = config?.principalOverride;
  const source = options.host?.principalSource ?? 'local-override';
  const guard: BridgeGuard = options.host?.guard ?? ((req) => isLocalRequest(req as IncomingMessage));
  const resolve: SessionLookup | undefined = override
    ? async () => ({ principalId: override, subject: subjectPrincipalToken(override), source })
    : (lookup ?? (config?.sessionUrl ? relaySessionLookup(config.sessionUrl, fetch, config.timeoutMs) : undefined));

  /** The signed-in person, or a failure the browser can act on. Never a guess. */
  async function whoIsCalling(req: ConsoleRequest): Promise<SignedInPerson> {
    if (!resolve) throw unavailable(wording.unconfigured);
    let person: SignedInPerson | undefined;
    try {
      person = await resolve(req.headers);
    } catch {
      throw unavailable('The sign-in service could not be reached.');
    }
    if (!person) {
      throw new BridgeFailure({ code: rpcCode.unauthenticated, reason: 'SIGNED_OUT', message: wording.signedOut });
    }
    return person;
  }

  async function relay(person: SignedInPerson, route: BridgeRoute, body: Buffer): Promise<Uint8Array> {
    if (!config || !request) throw unavailable(wording.unconfigured);
    let message;
    try {
      message = fromBinary(route.input, body, { readUnknownFields: false });
    } catch {
      throw new BridgeFailure({
        code: rpcCode.invalidArgument,
        reason: 'COMMAND_INVALID',
        message: wording.invalidRequest,
      });
    }
    if (route.admit) message = route.admit(message);
    let reply: ServiceReply;
    try {
      reply = await request(route.subject(person), toBinary(route.input, message), config.timeoutMs);
    } catch (error) {
      if (error instanceof Error && error.name === 'TimeoutError') {
        throw new BridgeFailure({
          code: rpcCode.deadlineExceeded,
          reason: 'SERVICE_TIMEOUT',
          message: `${wording.service} did not answer in time.`,
        });
      }
      throw unavailable(`${wording.service} could not be reached.`);
    }
    if (reply.errorCode !== undefined) throw new BridgeFailure(statusToFailure(reply.data, wording.service));
    let decoded;
    try {
      decoded = fromBinary(route.output, reply.data, { readUnknownFields: false });
    } catch {
      throw new BridgeFailure({
        code: rpcCode.internal,
        reason: 'MALFORMED_REPLY',
        message: `${wording.service} sent an unreadable reply.`,
      });
    }
    return toBinary(route.output, decoded);
  }

  async function handle(req: ConsoleRequest, res: ConsoleResponse, name: string) {
    res.setHeader('Cache-Control', 'no-store');
    const admitted = await guard(req);
    if (admitted === false) return void res.writeHead(403).end();
    if (admitted !== true) return sendFailure(res, new BridgeFailure(admitted));

    if (name === '/identity') {
      if (req.method !== 'GET') return void res.writeHead(405, { Allow: 'GET' }).end();
      try {
        if (!config) throw unavailable(wording.unconfigured);
        return sendJson(res, 200, options.identity(await whoIsCalling(req), config));
      } catch (error) {
        return sendFailure(res, error);
      }
    }

    const route = Object.hasOwn(options.routes, name) ? options.routes[name] : undefined;
    if (!route) return void res.writeHead(404).end();
    if (req.method !== 'POST') return void res.writeHead(405, { Allow: 'POST' }).end();
    if (req.headers['content-type'] !== protobufContentType) return void res.writeHead(415).end();

    const body = await readBody(req, options.maxBodyBytes);
    if (!body) return void res.writeHead(413).end();
    try {
      const reply = await relay(await whoIsCalling(req), route, body);
      res.writeHead(200, { 'Content-Type': protobufContentType, 'Cache-Control': 'no-store' }).end(Buffer.from(reply));
    } catch (error) {
      sendFailure(res, error);
    }
  }

  return {
    middleware(req, res, next) {
      const url = new URL(req.url ?? '/', 'http://bridge.invalid');
      if (url.pathname !== path && !url.pathname.startsWith(path + '/')) return next();
      void handle(req, res, url.pathname.slice(path.length)).catch(() => {
        if (!res.headersSent) res.writeHead(500).end();
      });
    },
    close: () => owned?.close(),
  };
}
