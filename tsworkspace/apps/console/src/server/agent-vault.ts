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
 * place a principal is named, and it is named from configuration, never from
 * the browser. The dev server has no console session to take a user from; the
 * configured principal stands in for the signed-in person.
 *
 * Replies are decoded with the generated schemas and encoded again without
 * unknown fields, so the browser receives only the fields this console knows.
 * The service never returns a secret value, and the bridge never logs a request.
 */

const SERVICE = 'AgentVaultService';
const REQUEST_SUBJECT_ROOT = 'agent_vault';
const ID_NAMESPACE = Buffer.from('trogonai-agentv1', 'ascii');
const MAX_BODY_BYTES = 64 * 1024;
const DEFAULT_TIMEOUT_MS = 10_000;
const SERVICE_ERROR_CODE_HEADER = 'Nats-Service-Error-Code';

export interface AgentVaultBridgeConfig {
  readonly natsUrl: string;
  readonly natsCredsFile?: string;
  readonly principalId: string;
  readonly agents: readonly BridgeAgent[];
  readonly timeoutMs: number;
}

/** What the service answered: protobuf bytes, or a micro error code with a `google.rpc.Status` body. */
export interface ServiceReply {
  readonly data: Uint8Array;
  readonly errorCode?: string;
}

export type ServiceRequest = (subject: string, payload: Uint8Array, timeoutMs: number) => Promise<ServiceReply>;

/** The part of a NATS connection the bridge uses. */
export type NatsRequester = Pick<NatsConnection, 'request'>;

/** Reads the bridge's configuration. Returns nothing while the NATS URL is unset, which leaves the bridge off. */
export function agentVaultConfigFromEnv(env: NodeJS.ProcessEnv): AgentVaultBridgeConfig | undefined {
  const natsUrl = env.TROGONAI_AGENT_VAULT_NATS_URL?.trim();
  if (!natsUrl) return undefined;
  const principalId = env.TROGONAI_AGENT_VAULT_PRINCIPAL_ID?.trim();
  if (!principalId) {
    throw new Error('TROGONAI_AGENT_VAULT_PRINCIPAL_ID must name the person the console acts as');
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
    principalId,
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

function lengthPrefixed(...fields: string[]): Buffer {
  return Buffer.concat(
    fields.map((field) => {
      const bytes = Buffer.from(field, 'utf8');
      const length = Buffer.alloc(8);
      length.writeBigUInt64BE(BigInt(bytes.length));
      return Buffer.concat([length, bytes]);
    }),
  );
}

/** The service's `VaultId::for_owner`: a UUIDv5 of the project and the owner under its namespace. */
export function vaultIdFor(projectId: string, principalToken: string): string {
  const digest = createHash('sha1')
    .update(ID_NAMESPACE)
    .update(lengthPrefixed('vault', projectId, principalToken))
    .digest()
    .subarray(0, 16);
  digest[6] = (digest[6]! & 0x0f) | 0x50;
  digest[8] = (digest[8]! & 0x3f) | 0x80;
  const hex = digest.toString('hex');
  return `${hex.slice(0, 8)}-${hex.slice(8, 12)}-${hex.slice(12, 16)}-${hex.slice(16, 20)}-${hex.slice(20)}`;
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
): AgentVaultBridge {
  const owned = config && !service ? connectedServiceRequest(config) : undefined;
  const request = service ?? owned?.request;
  const principalToken = config ? subjectPrincipalToken(config.principalId) : undefined;

  const subjectFor = (method: 'Execute' | 'Query') =>
    `${REQUEST_SUBJECT_ROOT}.person.${principalToken}.${SERVICE}.${method}`;

  async function relay<I extends DescMessage, O extends DescMessage>(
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
      reply = await request(subjectFor(method), toBinary(input, message), config.timeoutMs);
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

  async function handle(req: IncomingMessage, res: ServerResponse, route: string, search: URLSearchParams) {
    res.setHeader('Cache-Control', 'no-store');
    if (!isLocalRequest(req)) return void res.writeHead(403).end();

    if (route === '/identity') {
      if (req.method !== 'GET') return void res.writeHead(405, { Allow: 'GET' }).end();
      if (!config || !principalToken) {
        return sendFailure(res, unavailable('The Agent Vault service is not configured.').failure);
      }
      const projectId = search.get('projectId');
      if (!projectId) {
        return sendFailure(res, {
          code: rpcCode.invalidArgument,
          reason: 'COMMAND_INVALID',
          message: 'projectId is required.',
        });
      }
      const identity: BridgeIdentity = {
        principalId: config.principalId,
        vaultId: vaultIdFor(projectId, principalToken),
        agents: config.agents,
      };
      return sendJson(res, 200, identity);
    }

    const execute = route === '/execute';
    if (!execute && route !== '/query') return void res.writeHead(404).end();
    if (req.method !== 'POST') return void res.writeHead(405, { Allow: 'POST' }).end();
    if (req.headers['content-type'] !== protobufContentType) return void res.writeHead(415).end();

    const body = await readBody(req);
    if (!body) return void res.writeHead(413).end();
    try {
      const [input, output] = execute
        ? ([AgentVaultRequestSchema, AgentVaultAcceptedSchema] as const)
        : ([AgentVaultQuerySchema, AgentVaultQueryReplySchema] as const);
      const reply = await relay(execute ? 'Execute' : 'Query', body, input, output);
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
      void handle(req, res, url.pathname.slice(agentVaultBridgePath.length), url.searchParams).catch(() => {
        if (!res.headersSent) res.writeHead(500).end();
      });
    },
    close: () => owned?.close(),
  };
}
