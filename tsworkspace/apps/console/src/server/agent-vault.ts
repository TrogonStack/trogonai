import { createHash } from 'node:crypto';
import { readFileSync } from 'node:fs';
import type { IncomingMessage, ServerResponse } from 'node:http';

import { fromBinary, toBinary, type DescMessage, type MessageShape } from '@bufbuild/protobuf';
import { anyIs, anyUnpack } from '@bufbuild/protobuf/wkt';
import {
  connect,
  credsAuthenticator,
  headers as natsHeaders,
  Match,
  type NatsConnection,
} from '@nats-io/transport-node';
import {
  AgentVaultAcceptedSchema,
  AgentVaultQueryReplySchema,
  AgentVaultQuerySchema,
  AgentVaultRequestSchema,
  ErrorInfoSchema,
  StatusSchema,
} from '@trogonai/proto';

import {
  agentVaultBridgePath,
  protobufContentType,
  rpcCode,
  type BridgeAgent,
  type BridgeError,
  type BridgeIdentity,
} from '../features/agent-vault/http/wire';
import { isLocalRequest } from './llm-gateway';

/*
 * Relays the console's Agent Vault calls to the service's NATS request/reply
 * endpoints, `agent_vault.{kind}.{id}.AgentVaultService.Execute|Query`.
 *
 * The service takes the caller from the subject, so the bridge is the only
 * place a principal is named, and it is never named by the browser. The
 * principal is the person signed in to the Console relay: each request forwards
 * only the relay's session cookie to its `POST /auth/session`, which answers who
 * the cookie belongs to, and nothing is cached so a sign-out takes effect on the
 * next request. A request with no signed-in person is refused with 401 before
 * anything reaches NATS. `TROGONAI_AGENT_VAULT_PRINCIPAL_ID` is an explicit
 * local-dev override that names a fixed person instead, and cannot be combined
 * with the session lookup.
 *
 * Replies are decoded with the generated schemas and encoded again without
 * unknown fields, so the browser receives only the fields this console knows.
 * The service never returns a secret value, and the bridge never logs a request.
 */

const SERVICE = 'AgentVaultService';
const REQUEST_SUBJECT_ROOT = 'agent_vault';
const MAX_BODY_BYTES = 64 * 1024;
const DEFAULT_TIMEOUT_MS = 10_000;
const SERVICE_ERROR_CODE_HEADER = 'Nats-Service-Error-Code';
/** The Console relay's session cookie. Only this cookie is ever forwarded. */
const SESSION_COOKIE = '__Host-trogon_console';
const SESSION_PATH = '/auth/session';

export interface AgentVaultBridgeConfig {
  readonly natsUrl: string;
  readonly natsCredsFile?: string;
  /** The Console relay's origin, whose `/auth/session` names the signed-in person. */
  readonly sessionUrl?: string;
  /** Local-dev override: act as this person whatever the session says. */
  readonly principalOverride?: string;
  readonly agents: readonly BridgeAgent[];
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
  readonly source: BridgeIdentity['source'];
}

/** Resolves the person behind a browser request, or nothing when nobody is signed in. Throws when it cannot tell. */
export type SessionLookup = (headers: IncomingMessage['headers']) => Promise<SignedInPerson | undefined>;

export type ServiceRequest = (subject: string, payload: Uint8Array, timeoutMs: number) => Promise<ServiceReply>;

/** The part of a NATS connection the bridge uses. */
export type NatsRequester = Pick<NatsConnection, 'request'>;

/** Reads the bridge's configuration. Returns nothing while the NATS URL is unset, which leaves the bridge off. */
export function agentVaultConfigFromEnv(env: NodeJS.ProcessEnv): AgentVaultBridgeConfig | undefined {
  const natsUrl = env.TROGONAI_AGENT_VAULT_NATS_URL?.trim();
  if (!natsUrl) return undefined;
  const principalOverride = env.TROGONAI_AGENT_VAULT_PRINCIPAL_ID?.trim();
  const sessionUrl = env.TROGONAI_AGENT_VAULT_SESSION_URL?.trim();
  if (principalOverride && sessionUrl) {
    throw new Error(
      'TROGONAI_AGENT_VAULT_PRINCIPAL_ID is a local-dev override and cannot be combined with TROGONAI_AGENT_VAULT_SESSION_URL',
    );
  }
  if (!principalOverride && !sessionUrl) {
    throw new Error(
      'TROGONAI_AGENT_VAULT_SESSION_URL must name the Console relay that signs people in (or set TROGONAI_AGENT_VAULT_PRINCIPAL_ID for local development)',
    );
  }
  if (sessionUrl) {
    let url: URL;
    try {
      url = new URL(sessionUrl);
    } catch {
      throw new Error('TROGONAI_AGENT_VAULT_SESSION_URL must be an absolute URL');
    }
    if (url.origin === 'null' || url.pathname !== '/' || url.search !== '' || url.hash !== '') {
      throw new Error('TROGONAI_AGENT_VAULT_SESSION_URL must be an origin without a path');
    }
  }
  const timeout = env.TROGONAI_AGENT_VAULT_TIMEOUT_MS?.trim();
  const timeoutMs = timeout === undefined || timeout === '' ? DEFAULT_TIMEOUT_MS : Number(timeout);
  if (!Number.isInteger(timeoutMs) || timeoutMs < 1 || timeoutMs > 120_000) {
    throw new Error('TROGONAI_AGENT_VAULT_TIMEOUT_MS must be an integer between 1 and 120000');
  }
  const creds = env.TROGONAI_AGENT_VAULT_NATS_CREDS?.trim();
  return {
    natsUrl,
    ...(creds ? { natsCredsFile: creds } : {}),
    ...(sessionUrl ? { sessionUrl: new URL(sessionUrl).origin } : {}),
    ...(principalOverride ? { principalOverride } : {}),
    agents: parseAgents(env.TROGONAI_AGENT_VAULT_AGENTS),
    timeoutMs,
  };
}

function parseAgents(raw: string | undefined): readonly BridgeAgent[] {
  if (raw === undefined || raw.trim() === '') return [];
  const invalid = () =>
    new Error('TROGONAI_AGENT_VAULT_AGENTS must be a JSON array of {"agentId": string, "name": string}');
  let parsed: unknown;
  try {
    parsed = JSON.parse(raw);
  } catch {
    throw invalid();
  }
  if (!Array.isArray(parsed)) throw invalid();
  return parsed.map((entry): BridgeAgent => {
    if (typeof entry !== 'object' || entry === null) throw invalid();
    const { agentId, name } = entry as Record<string, unknown>;
    if (typeof agentId !== 'string' || agentId === '' || typeof name !== 'string') throw invalid();
    return { agentId, name };
  });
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
export function connectedServiceRequest(config: AgentVaultBridgeConfig): { request: ServiceRequest; close(): void } {
  let connecting: Promise<NatsConnection> | undefined;
  const open = () => {
    connecting ??= connect({
      servers: config.natsUrl,
      name: 'trogonai-console-agent-vault',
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

class BridgeFailure extends Error {
  constructor(readonly failure: BridgeError) {
    super(failure.message);
  }
}

const signedOut = () =>
  new BridgeFailure({
    code: rpcCode.unauthenticated,
    reason: 'SIGNED_OUT',
    message: 'Sign in to use the Agent Vault.',
  });

const unavailable = (message: string) =>
  new BridgeFailure({ code: rpcCode.unavailable, reason: 'SERVICE_UNAVAILABLE', message });

function statusToFailure(data: Uint8Array): BridgeError {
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
    return {
      code: rpcCode.internal,
      reason: 'MALFORMED_REPLY',
      message: 'The Agent Vault service sent an unreadable error.',
    };
  }
}

async function readBody(req: IncomingMessage): Promise<Buffer | undefined> {
  const chunks: Buffer[] = [];
  let size = 0;
  for await (const chunk of req) {
    const buffer = chunk as Buffer;
    size += buffer.length;
    if (size > MAX_BODY_BYTES) return undefined;
    chunks.push(buffer);
  }
  return Buffer.concat(chunks);
}

function sendJson(res: ServerResponse, status: number, body: unknown) {
  res.writeHead(status, { 'Content-Type': 'application/json', 'Cache-Control': 'no-store' }).end(JSON.stringify(body));
}

function sendFailure(res: ServerResponse, failure: BridgeError) {
  sendJson(res, httpStatus(failure.code), { error: failure });
}

export interface AgentVaultBridge {
  readonly middleware: (req: IncomingMessage, res: ServerResponse, next: () => void) => void;
  close(): void;
}

/**
 * Connect-style middleware for `/__console/agent-vault`. Without a
 * configuration it answers 503 so the browser reports a missing service
 * instead of a missing route.
 */
export function agentVaultBridge(
  config: AgentVaultBridgeConfig | undefined,
  service?: ServiceRequest,
  lookup?: SessionLookup,
): AgentVaultBridge {
  const owned = config && !service ? connectedServiceRequest(config) : undefined;
  const request = service ?? owned?.request;
  const override = config?.principalOverride;
  const resolve: SessionLookup | undefined = override
    ? async () => ({ principalId: override, subject: subjectPrincipalToken(override), source: 'local-override' })
    : (lookup ?? (config?.sessionUrl ? relaySessionLookup(config.sessionUrl, fetch, config.timeoutMs) : undefined));

  /** The signed-in person, or a failure the browser can act on. Never a guess. */
  async function whoIsCalling(req: IncomingMessage): Promise<SignedInPerson> {
    if (!resolve) throw unavailable('The Agent Vault service is not configured.');
    let person: SignedInPerson | undefined;
    try {
      person = await resolve(req.headers);
    } catch {
      throw unavailable('The sign-in service could not be reached.');
    }
    if (!person) throw signedOut();
    return person;
  }

  const subjectFor = (person: SignedInPerson, method: 'Execute' | 'Query') =>
    `${REQUEST_SUBJECT_ROOT}.person.${person.subject}.${SERVICE}.${method}`;

  async function relay<I extends DescMessage, O extends DescMessage>(
    person: SignedInPerson,
    method: 'Execute' | 'Query',
    body: Buffer,
    input: I,
    output: O,
  ): Promise<MessageShape<O>> {
    if (!config || !request) throw unavailable('The Agent Vault service is not configured.');
    let message: MessageShape<I>;
    try {
      message = fromBinary(input, body, { readUnknownFields: false });
    } catch {
      throw new BridgeFailure({
        code: rpcCode.invalidArgument,
        reason: 'COMMAND_INVALID',
        message: 'The request is not a valid Agent Vault message.',
      });
    }
    let reply: ServiceReply;
    try {
      reply = await request(subjectFor(person, method), toBinary(input, message), config.timeoutMs);
    } catch (error) {
      if (error instanceof Error && error.name === 'TimeoutError') {
        throw new BridgeFailure({
          code: rpcCode.deadlineExceeded,
          reason: 'SERVICE_TIMEOUT',
          message: 'The Agent Vault service did not answer in time.',
        });
      }
      throw unavailable('The Agent Vault service could not be reached.');
    }
    if (reply.errorCode !== undefined) throw new BridgeFailure(statusToFailure(reply.data));
    try {
      return fromBinary(output, reply.data, { readUnknownFields: false });
    } catch {
      throw new BridgeFailure({
        code: rpcCode.internal,
        reason: 'MALFORMED_REPLY',
        message: 'The Agent Vault service sent an unreadable reply.',
      });
    }
  }

  async function handle(req: IncomingMessage, res: ServerResponse, route: string) {
    res.setHeader('Cache-Control', 'no-store');
    if (!isLocalRequest(req)) return void res.writeHead(403).end();

    if (route === '/identity') {
      if (req.method !== 'GET') return void res.writeHead(405, { Allow: 'GET' }).end();
      if (!config) return sendFailure(res, unavailable('The Agent Vault service is not configured.').failure);
      try {
        const person = await whoIsCalling(req);
        const identity: BridgeIdentity = {
          principalId: person.principalId,
          source: person.source,
          agents: config.agents,
        };
        return sendJson(res, 200, identity);
      } catch (error) {
        if (error instanceof BridgeFailure) return sendFailure(res, error.failure);
        return sendFailure(res, { code: rpcCode.internal, reason: 'INTERNAL', message: 'The bridge failed.' });
      }
    }

    const execute = route === '/execute';
    if (!execute && route !== '/query') return void res.writeHead(404).end();
    if (req.method !== 'POST') return void res.writeHead(405, { Allow: 'POST' }).end();
    if (req.headers['content-type'] !== protobufContentType) return void res.writeHead(415).end();

    const body = await readBody(req);
    if (!body) return void res.writeHead(413).end();
    try {
      const person = await whoIsCalling(req);
      const [input, output] = execute
        ? ([AgentVaultRequestSchema, AgentVaultAcceptedSchema] as const)
        : ([AgentVaultQuerySchema, AgentVaultQueryReplySchema] as const);
      const reply = await relay(person, execute ? 'Execute' : 'Query', body, input, output);
      res
        .writeHead(200, { 'Content-Type': protobufContentType, 'Cache-Control': 'no-store' })
        .end(Buffer.from(toBinary(output, reply as never)));
    } catch (error) {
      if (error instanceof BridgeFailure) return sendFailure(res, error.failure);
      return sendFailure(res, { code: rpcCode.internal, reason: 'INTERNAL', message: 'The bridge failed.' });
    }
  }

  return {
    middleware(req, res, next) {
      const url = new URL(req.url ?? '/', 'http://bridge.invalid');
      if (url.pathname !== agentVaultBridgePath && !url.pathname.startsWith(agentVaultBridgePath + '/')) return next();
      void handle(req, res, url.pathname.slice(agentVaultBridgePath.length)).catch(() => {
        if (!res.headersSent) res.writeHead(500).end();
      });
    },
    close: () => owned?.close(),
  };
}
