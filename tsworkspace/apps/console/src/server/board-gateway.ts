import { randomBytes } from 'node:crypto';
import { request as httpRequest, type IncomingMessage, type ServerResponse } from 'node:http';
import { request as httpsRequest } from 'node:https';
import type { Duplex } from 'node:stream';

import type { BoardNats } from './board-nats-config.ts';
import {
  boardTerminalTarget,
  forwardTerminalUpgrade,
  type TerminalAnswer,
  type TerminalGrant,
} from './board-terminal.ts';
import { headerValues, matchesHost } from './console-http.ts';
import { RelayStartupError } from './provider-relay.ts';

export const boardServiceName = 'trogonai.board.v1alpha1.BoardService';
export const boardStatusPath = '/board/status';
export const boardTokenPath = '/board/token';

// Methods that hand their caller a Board credential. Board answers NarrowHandle with an access token, and it refuses
// a browser only when it runs behind the trusted proxy itself: here it sees the bearer this server attached and would
// issue one. So these never leave the Console server, in any sign-in mode, and the page gets the 404 of any unknown
// path.
export const refusedBoardMethods = ['NarrowHandle'] as const;

// Every other unary and streaming method of trogonai.board.v1alpha1.BoardService. The test beside this file compares
// both lists with the generated service descriptor in both directions, so a method added to the proto fails the
// build until it is reviewed here.
export const boardMethods = [
  'MoveIssueArtifact',
  'ListTenantIssueDefinitions',
  'InitializeTenantIssueDefinitions',
  'SaveTenantIssueDefinition',
  'DeleteTenantIssueDefinition',
  'BindGatewayLocation',
  'UnbindGatewayLocation',
  'ListGatewayBindings',
  'ListGatewayPoisonRecords',
  'DismissGatewayPoisonRecord',
  'ReplayGatewayPoisonRecord',
  'ListArtifactVersions',
  'GetArtifactVersion',
  'GetArtifactMedia',
  'RestoreArtifactVersion',
  'CreateIssueArtifact',
  'GetIssueArtifact',
  'ListIssueArtifacts',
  'UpdateIssueArtifact',
  'DeleteIssueArtifact',
  'ListIssueMetadata',
  'GetIssueMetadata',
  'LinkIssueWork',
  'ListIssueWork',
  'GetGitHubAutomation',
  'SaveGitHubAutomationRule',
  'SaveGitHubIssueLink',
  'RevokeGitHubIssueLink',
  'ReevaluateGitHubAutomation',
  'ProposeIssueSuggestion',
  'ListIssueSuggestions',
  'ApproveIssueSuggestion',
  'DismissIssueSuggestion',
  'ListIssueForms',
  'GetIssueAttachment',
  'GetIssueForm',
  'SaveIssueForm',
  'DeleteIssueForm',
  'SubmitIssueForm',
  'ListBoardProjects',
  'GetBoardProject',
  'CreateBoardProject',
  'ChangeBoardProject',
  'GetIssueTriage',
  'ListIssueTriage',
  'TakeIssueTriage',
  'ReassignIssueTriage',
  'AcceptIssueTriage',
  'DeclineIssueTriage',
  'DuplicateIssueTriage',
  'SnoozeIssueTriage',
  'SaveIssueMetadata',
  'DeleteIssueMetadata',
  'CreateIssue',
  'ListIssueComments',
  'GetIssueComment',
  'UpdateIssueComment',
  'DeleteIssueComment',
  'GetBoardEvent',
  'ListMilestoneLabels',
  'GetIssue',
  'DeleteIssue',
  'GetIssueDeletion',
  'UpdateIssue',
  'PrepareIssueClone',
  'CloneIssue',
  'TransferIssue',
  'ResolveIssueLocation',
  'CloseIssue',
  'ReopenIssue',
  'ListIssues',
  'GetBoardInsights',
  'DiscoverIssues',
  'ListIssueAssignees',
  'GetIssueAssignee',
  'AssignIssue',
  'SearchIssues',
  'GetRepositoryBoard',
  'GetBoardWorkflow',
  'CreateBoardWorkflowStep',
  'UpdateBoardWorkflowStep',
  'RetireBoardWorkflowStep',
  'SetBoardWorkflowReference',
  'ClearBoardWorkflowReference',
  'GetIssueRelationships',
  'ChangeIssueRelationships',
  'EnqueueIssue',
  'ListIssueViews',
  'SaveIssueView',
  'DuplicateDashboardView',
  'SetIssueViewPin',
  'DeleteIssueView',
  'GetIssueCollaboration',
  'ChangeIssueCollaboration',
  'SetIssueSubscription',
  'ReadIssueNotifications',
  'ReadInbox',
  'MarkInboxRead',
  'AcknowledgeInbox',
  'DismissInboxItem',
  'SnoozeInboxItem',
  'SetInboxReminder',
  'MutateBoard',
  'ListActors',
  'ListWatchers',
  'RegisterSchema',
  'GetSchema',
  'CreateSchedule',
  'GetSchedule',
  'CancelSchedule',
  'ListSchedules',
  'ListBoards',
  'GetBoard',
  'ExplainAccess',
  'WriteMessage',
  'ChangeMessageReaction',
  'ListThreads',
  'GetThread',
  'ListTasks',
  'GetBoardAgents',
  'ChangeTask',
  'CompleteTaskWithArtifacts',
  'CreatePlan',
  'ClaimNext',
  'ReadEvents',
  'Wait',
  'Tail',
] as const;

// Long-lived calls end when the browser disconnects, not on the unary deadline.
const longLived = new Set<string>(['Tail', 'Wait']);

export const boardPaths: ReadonlySet<string> = new Set(boardMethods.map((method) => `/${boardServiceName}/${method}`));

export type BoardCredentials = 'trusted-proxy' | 'oidc' | 'dev-token' | 'token-entry';
export type BoardState = 'ready' | 'not-configured' | 'credential-unavailable' | 'sign-in-required' | 'token-required';
// Who Board will see the caller as: the issuer and subject of the credential the Console server attaches.
export type BoardIdentity = { issuer: string; subject: string; displayName?: string };
// `terminal` is a separate capability: the page only offers terminal controls when this server can open the socket.
export type BoardStatus = {
  state: BoardState;
  credentials: 'proxy' | 'server' | 'session' | 'token-entry' | 'none';
  terminal: boolean;
  identity?: BoardIdentity;
  // Direct sign-in only: names the sign-in this answer is about. The page sends it back on every Board call, so a tab
  // left open across another sign-in is refused instead of acting as the new person.
  sessionTag?: string;
};
// Whether the session tag a page sent still names the session its request authenticates with.
export type SessionCheck = 'current' | 'changed' | 'signed-out';

// The Board REST routes the channel inspector uses besides the RPC service: channel attachment upload and
// download, the Slack external delivery records of a thread, and the check that the worker of its task is alive.
// The page always POSTs, so the Console origin check covers reads too, and the Console server calls the Board route
// with its own method.
export const boardRestPrefix = '/board/v1alpha1/boards/';
// Matches ATTACHMENT_LIMIT in board-runtime, so an oversized upload never leaves the Console server.
export const boardAttachmentLimit = 4 * 1024 * 1024;

export type BoardRoute = {
  method: 'GET' | 'POST';
  path: string;
  // Request headers the Board call carries besides the credential.
  headers: readonly string[];
  // Response headers the page receives besides the status and body.
  replies: readonly string[];
  upload?: boolean;
  longLived?: boolean;
};

const rpcRequestHeaders = [
  'accept',
  'content-type',
  'content-length',
  'connect-protocol-version',
  'connect-timeout-ms',
];
const uploadHeaders = ['content-type', 'content-length', 'x-board-filename'];
const fileReplies = [
  'content-type',
  'content-length',
  'content-disposition',
  'content-security-policy',
  'x-content-type-options',
  'cache-control',
];
const segment = /^[A-Za-z0-9_~:.-]{1,256}$/;

// Each path segment is decoded, checked against the identifier characters Board uses, and encoded again,
// so a page can encode IDs as usual and nothing outside an identifier reaches the Board path.
function segments(rest: string): string[] | undefined {
  const parts: string[] = [];
  for (const raw of rest.split('/')) {
    let value: string;
    try {
      value = decodeURIComponent(raw);
    } catch {
      return undefined;
    }
    if (!segment.test(value) || value === '.' || value === '..') return undefined;
    parts.push(encodeURIComponent(value));
  }
  return parts;
}

export function boardRestRoute(target: string): BoardRoute | undefined {
  if (!target.startsWith(boardRestPrefix)) return undefined;
  const parts = segments(target.slice(boardRestPrefix.length));
  if (!parts) return undefined;
  const [boardId, kind, id, tail] = parts;
  const base = `/v1alpha1/boards/${boardId}`;
  if (kind === 'attachments' && parts.length === 2) {
    return {
      method: 'POST',
      path: `${base}/attachments`,
      headers: uploadHeaders,
      replies: ['content-type'],
      upload: true,
    };
  }
  if (kind === 'attachments' && parts.length === 3) {
    return { method: 'GET', path: `${base}/attachments/${id}`, headers: [], replies: fileReplies };
  }
  if (kind === 'threads' && parts.length === 4 && (tail === 'external' || tail === 'live-run')) {
    return {
      method: 'GET',
      path: `${base}/threads/${id}/${tail}`,
      headers: [],
      replies: ['content-type', 'cache-control'],
    };
  }
  return undefined;
}

function rpcRoute(method: string): BoardRoute {
  return {
    method: 'POST',
    path: `/${boardServiceName}/${method}`,
    headers: rpcRequestHeaders,
    replies: ['content-type'],
    longLived: longLived.has(method),
  };
}

const bearer = /^Bearer [A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+$/i;
const jwtShape = /^[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+$/;
const sessionTag = /^[A-Za-z0-9_-]+$/;

// Reads the claims of a token the relay already verified. Nothing here trusts them for access: Board verifies the
// token again on every call. They only tell the page who it is signed in as, the same way Board names the person.
export function tokenClaims(token: string): { identity?: BoardIdentity; expiresAtMs?: number } {
  try {
    const claims = JSON.parse(Buffer.from(token.split('.')[1] ?? '', 'base64url').toString('utf8')) as Record<
      string,
      unknown
    >;
    const text = (value: unknown) => (typeof value === 'string' && value !== '' ? value : undefined);
    const issuer = text(claims.iss);
    const subject = text(claims.sub);
    const displayName = text(claims.preferred_username) ?? text(claims.email) ?? text(claims.name);
    const expiresAtMs = typeof claims.exp === 'number' && Number.isFinite(claims.exp) ? claims.exp * 1000 : undefined;
    const identity =
      issuer && subject ? { issuer, subject, ...(displayName === undefined ? {} : { displayName }) } : undefined;
    return { identity, expiresAtMs };
  } catch {
    return {};
  }
}

function plaintextAllowed({ hostname }: URL) {
  return (
    ['localhost', '127.0.0.1', '[::1]'].includes(hostname) ||
    !hostname.includes('.') ||
    hostname.endsWith('.svc') ||
    hostname.endsWith('.svc.cluster.local')
  );
}

function parseUpstream(name: string, noun: string, value: string | undefined): URL | undefined {
  if (value === undefined || value === '') return undefined;
  const invalid = () =>
    new RelayStartupError(
      `Set ${name} to the ${noun} origin, for example https://board.internal, with no credentials, path, query or fragment. Plain http is only for loopback and in-cluster service names.`,
    );
  let url: URL;
  try {
    url = new URL(value);
  } catch {
    throw invalid();
  }
  if (
    (url.protocol !== 'https:' && url.protocol !== 'http:') ||
    url.username ||
    url.password ||
    url.pathname !== '/' ||
    url.search ||
    url.hash ||
    (url.protocol === 'http:' && !plaintextAllowed(url))
  ) {
    throw invalid();
  }
  return url;
}

// TROGONAI_BOARD_UPSTREAM_URL names the Board gateway origin the Console server forwards to.
export function boardUpstream(value: string | undefined): URL | undefined {
  return parseUpstream('TROGONAI_BOARD_UPSTREAM_URL', 'Board gateway', value);
}

// TROGONAI_BOARD_TERMINAL_UPSTREAM_URL names the origin that serves /v1/ws. The Board server does not serve
// it: the sandbox WebSocket gateway does. It follows the same rules as the Board upstream and defaults to it.
export function boardTerminalUpstream(value: string | undefined): URL | undefined {
  return parseUpstream('TROGONAI_BOARD_TERMINAL_UPSTREAM_URL', 'sandbox WebSocket gateway', value);
}

function refuse(res: ServerResponse, status: number, code: string, message: string, state: string) {
  res
    .writeHead(status, { 'Content-Type': 'application/json', 'TrogonAI-Board-State': state })
    .end(JSON.stringify({ code, message }));
}

// The page reads this header on a 409 as "the session this tab shows was replaced".
function sessionChanged(res: ServerResponse) {
  res.writeHead(409, { 'TrogonAI-Session': 'mismatch' }).end();
}

function tooLarge(res: ServerResponse) {
  res
    .writeHead(413, { 'Content-Type': 'application/json', Connection: 'close' })
    .end(JSON.stringify({ code: 'too_large', message: 'attachments are at most 4 MB' }));
}

// Local token entry keeps a pasted Board token in this server's memory, keyed by an HttpOnly cookie, so page
// JavaScript never holds it (ADR 0018). Only the local development server offers it.
export type BoardTokenStore = {
  get(req: IncomingMessage): string | undefined;
  // Returns the Set-Cookie value that binds the browser to the token.
  save(req: IncomingMessage, token: string): string | undefined;
  // Returns the Set-Cookie value that clears the binding.
  forget(req: IncomingMessage): string;
};

const tokenCookie = 'trogon_board_token';
const maxStoredTokens = 64;

function cookieValue(req: IncomingMessage, name: string): string | undefined {
  const headers = headerValues(req, 'cookie');
  if (headers?.length !== 1) return undefined;
  const values = headers[0]
    .split(';')
    .map((pair) => pair.trim())
    .filter((pair) => pair.startsWith(`${name}=`))
    .map((pair) => pair.slice(name.length + 1));
  return values.length === 1 && /^[A-Za-z0-9_-]{43}$/.test(values[0]) ? values[0] : undefined;
}

export function boardTokenStore(): BoardTokenStore {
  const tokens = new Map<string, string>();
  const clear = `${tokenCookie}=; Path=/; HttpOnly; SameSite=Strict; Max-Age=0`;
  return {
    get: (req) => {
      const id = cookieValue(req, tokenCookie);
      return id === undefined ? undefined : tokens.get(id);
    },
    save: (req, token) => {
      if (!jwtShape.test(token) || token.length > 8192) return undefined;
      const previous = cookieValue(req, tokenCookie);
      if (previous !== undefined) tokens.delete(previous);
      // The oldest pasted token goes first; this only bounds memory on a developer's machine.
      if (tokens.size >= maxStoredTokens) tokens.delete(tokens.keys().next().value!);
      const id = randomBytes(32).toString('base64url');
      tokens.set(id, token);
      return `${tokenCookie}=${id}; Path=/; HttpOnly; SameSite=Strict`;
    },
    forget: (req) => {
      const id = cookieValue(req, tokenCookie);
      if (id !== undefined) tokens.delete(id);
      return clear;
    },
  };
}

async function readJson(req: IncomingMessage, limit: number): Promise<unknown> {
  let size = 0;
  const chunks: Buffer[] = [];
  for await (const chunk of req as AsyncIterable<Buffer>) {
    size += chunk.length;
    if (size > limit) throw new Error('Body too large');
    chunks.push(chunk);
  }
  return JSON.parse(Buffer.concat(chunks).toString('utf8'));
}

type SandboxSession = { token: string; expiresAtMs: number };

// Mints a short-lived sandbox session with the operator's server-held API key, as the terminal guide asks of the
// edge in front of the sandbox WebSocket gateway. The key and the session token never reach the page.
export function mintSandboxSession(upstream: URL, apiKey: string): Promise<SandboxSession> {
  return new Promise((resolve, reject) => {
    const send = upstream.protocol === 'https:' ? httpsRequest : httpRequest;
    const call = send(
      {
        hostname: upstream.hostname.replace(/^\[|\]$/g, ''),
        port: upstream.port || (upstream.protocol === 'https:' ? 443 : 80),
        method: 'POST',
        path: '/v1/sessions',
        headers: { 'X-Sandbox-API-Key': apiKey, 'Content-Length': '0' },
        agent: false,
        signal: AbortSignal.timeout(5_000),
      },
      (reply) => {
        if (reply.statusCode !== 201 && reply.statusCode !== 200) {
          reply.resume();
          return reject(new Error('The sandbox gateway refused to mint a session.'));
        }
        readJson(reply, 16 * 1024).then((body) => {
          const { token, expires_at: expiresAt } = (body ?? {}) as { token?: unknown; expires_at?: unknown };
          if (
            typeof token === 'string' &&
            /^[A-Za-z0-9_-]{16,512}$/.test(token) &&
            typeof expiresAt === 'number' &&
            Number.isFinite(expiresAt)
          ) {
            resolve({ token, expiresAtMs: expiresAt * 1000 });
          } else {
            reject(new Error('The sandbox gateway returned an unusable session.'));
          }
        }, reject);
      },
    );
    call.once('error', reject);
    call.end();
  });
}

export type BoardGatewayOptions = {
  upstream?: URL;
  nats?: BoardNats;
  // Serves the terminal WebSocket only. Defaults to `upstream` when unset.
  terminalUpstream?: URL;
  credentials: BoardCredentials;
  // Only the local development server holds a static Board token. A deployment never sets it.
  devToken?: string;
  // Local token entry only: where pasted tokens live. Required when `credentials` is 'token-entry'.
  tokens?: BoardTokenStore;
  // Direct sign-in holds the session in the relay, not in this server. This asks the relay for the signed-in
  // person's token, with only the browser's own cookie, or resolves undefined when there is no live session.
  // It rejects when the relay cannot answer. The token is attached to the Board call and never reaches the page.
  sessionToken?: (req: IncomingMessage) => Promise<string | undefined>;
  // Compares the session tag a page sent with the session the request authenticates with, and rejects when that cannot
  // be answered. Board checks a tag only behind its own trusted proxy, and the sandbox gateway never does, so this
  // server is the one that refuses a replaced session. Without it a tag names no known session and is refused.
  verifySession?: (req: IncomingMessage, tag: string) => Promise<SessionCheck>;
  // Direct sign-in only: the tag of the request's own session, which the status hands to the page.
  sessionTag?: (req: IncomingMessage) => string | undefined;
  // Local direct sign-in only: the operator's sandbox API key. With it, a signed-in person's terminal upgrade gets a
  // freshly minted sandbox session attached server side. Without it the terminal answers 503.
  sandboxApiKey?: string;
  // The caller proves the request came from the Console page. Board calls are POST only.
  sameOrigin: (req: IncomingMessage) => boolean;
};

export function boardGateway(options: BoardGatewayOptions) {
  const { upstream, credentials, devToken, tokens, sessionToken, sandboxApiKey, sameOrigin } = options;
  const terminalUpstream = options.terminalUpstream ?? upstream;
  const state: BoardState = !upstream
    ? 'not-configured'
    : (credentials === 'oidc' && !sessionToken) ||
        (credentials === 'dev-token' && !devToken) ||
        (credentials === 'token-entry' && !tokens)
      ? 'credential-unavailable'
      : 'ready';
  // Matches the upgrade refusal below, so the page only offers a terminal this server can open. Direct sign-in needs
  // the operator's sandbox API key to mint a session per signed-in person.
  const terminalForwarded =
    terminalUpstream !== undefined &&
    (credentials === 'trusted-proxy' ||
      (credentials === 'dev-token' && !!devToken) ||
      (credentials === 'token-entry' && !!tokens) ||
      (credentials === 'oidc' && !!sessionToken && !!sandboxApiKey));
  const fixed: BoardStatus = {
    state,
    credentials: state !== 'ready' ? 'none' : credentials === 'trusted-proxy' ? 'proxy' : 'server',
    terminal: state === 'ready' && terminalForwarded,
  };

  // Board's own answer that the credential no longer works (an expired token, a revoked session) asks the page
  // to sign in again instead of surfacing as an error.
  const expired: BoardState | undefined =
    credentials === 'token-entry' ? 'token-required' : credentials === 'dev-token' ? undefined : 'sign-in-required';
  let refusedToken: string | undefined;

  async function status(req: IncomingMessage): Promise<BoardStatus> {
    if (state !== 'ready') return fixed;
    if (credentials === 'token-entry') {
      const held = tokens!.get(req) !== undefined;
      return {
        state: held ? 'ready' : 'token-required',
        credentials: 'token-entry',
        terminal: held && fixed.terminal,
      };
    }
    if (credentials !== 'oidc') return fixed;
    const token = await sessionToken!(req);
    if (token === undefined) return { state: 'sign-in-required', credentials: 'session', terminal: false };
    if (refusedToken !== undefined && refusedToken !== token) refusedToken = undefined;
    if (refusedToken === token) return { state: 'sign-in-required', credentials: 'session', terminal: false };
    const { identity, expiresAtMs } = tokenClaims(token);
    if (expiresAtMs !== undefined && expiresAtMs <= Date.now())
      return { state: 'sign-in-required', credentials: 'session', terminal: false };
    const tag = options.sessionTag?.(req);
    return {
      state: 'ready',
      credentials: 'session',
      terminal: fixed.terminal,
      ...(identity ? { identity } : {}),
      ...(tag === undefined ? {} : { sessionTag: tag }),
    };
  }

  async function checkSession(req: IncomingMessage, tag: string): Promise<SessionCheck> {
    return options.verifySession ? options.verifySession(req, tag) : 'changed';
  }

  // Every Board call passes here, so no route can forward a tag the session no longer matches.
  function admit(req: IncomingMessage, res: ServerResponse, target: URL, route: BoardRoute) {
    const tags = headerValues(req, 'trogonai-session');
    if (!tags) return forward(req, res, target, route);
    if (tags.length !== 1 || !sessionTag.test(tags[0])) return sessionChanged(res);
    let closed = false;
    res.once('close', () => (closed = true));
    checkSession(req, tags[0]).then(
      (check) => {
        if (closed) return;
        if (check === 'changed') return sessionChanged(res);
        if (check === 'signed-out')
          return refuse(res, 401, 'unauthenticated', 'Sign in to use Board.', 'sign-in-required');
        forward(req, res, target, route, tags[0]);
      },
      () => {
        if (!closed) refuse(res, 502, 'unavailable', 'The Console sign-in service did not answer.', 'unavailable');
      },
    );
  }

  function forward(req: IncomingMessage, res: ServerResponse, target: URL, route: BoardRoute, tag?: string) {
    const headers: Record<string, string> = {};
    for (const name of route.headers) {
      const values = headerValues(req, name);
      if (!values) continue;
      if (values.length !== 1) return res.writeHead(400).end();
      headers[name] = values[0];
    }
    if (route.upload) {
      const length = headers['content-length'];
      if (length !== undefined && !(/^\d{1,10}$/.test(length) && Number(length) <= boardAttachmentLimit)) {
        return tooLarge(res);
      }
    }
    if (credentials === 'trusted-proxy') {
      // Only the Board gateway verifies the signature and authorizes the subject.
      const authorization = headerValues(req, 'authorization');
      if (authorization?.length !== 1 || !bearer.test(authorization[0])) {
        return refuse(res, 401, 'unauthenticated', 'Sign in to use Board.', 'sign-in-required');
      }
      headers.authorization = authorization[0];
      if (tag !== undefined) headers['board-session'] = tag;
    } else if (credentials === 'oidc') {
      if (!sessionToken) return refuse(res, 503, 'unavailable', 'Board is not available.', 'credential-unavailable');
      const aborted = new AbortController();
      res.once('close', () => aborted.abort());
      sessionToken(req).then(
        (token) => {
          if (aborted.signal.aborted) return;
          const expiresAtMs = token === undefined ? undefined : tokenClaims(token).expiresAtMs;
          // A token past its expiry never leaves this server: the person signs in again instead.
          if (token === undefined || (expiresAtMs !== undefined && expiresAtMs <= Date.now()))
            return refuse(res, 401, 'unauthenticated', 'Sign in to use Board.', 'sign-in-required');
          dispatch(req, res, target, route, { ...headers, authorization: `Bearer ${token}` });
        },
        () => {
          if (!aborted.signal.aborted)
            refuse(res, 502, 'unavailable', 'The Board gateway did not answer.', 'unavailable');
        },
      );
      return;
    } else if (credentials === 'token-entry') {
      const token = tokens?.get(req);
      if (token === undefined)
        return refuse(res, 401, 'unauthenticated', 'Enter a Board access token.', 'token-required');
      headers.authorization = `Bearer ${token}`;
    } else {
      headers.authorization = `Bearer ${devToken}`;
    }
    dispatch(req, res, target, route, headers);
  }

  function dispatch(
    req: IncomingMessage,
    res: ServerResponse,
    target: URL,
    route: BoardRoute,
    headers: Record<string, string>,
  ) {
    function unauthorized() {
      if (expired === undefined) return;
      res.setHeader('TrogonAI-Board-State', expired);
      if (credentials === 'oidc') refusedToken = headers.authorization?.slice('Bearer '.length);
      if (credentials === 'token-entry') res.setHeader('Set-Cookie', tokens!.forget(req));
    }
    let refused = false;
    const fail = () => {
      if (refused || res.destroyed) return;
      if (res.headersSent) res.destroy();
      else refuse(res, 502, 'unavailable', 'The Board gateway did not answer.', 'unavailable');
    };
    const rpc = options.nats?.routes.get(route.path);
    if (rpc) {
      void rpc(req, res, headers, unauthorized).catch(fail);
      return;
    }
    const send = target.protocol === 'https:' ? httpsRequest : httpRequest;
    const call = send({
      hostname: target.hostname.replace(/^\[|\]$/g, ''),
      port: target.port || (target.protocol === 'https:' ? 443 : 80),
      method: route.method,
      path: route.path,
      headers,
      agent: false,
      signal: route.longLived ? undefined : AbortSignal.timeout(75_000),
    });
    req.once('error', () => call.destroy());
    res.once('close', () => call.destroy());
    call.once('error', fail);
    call.once('response', (reply) => {
      reply.once('error', fail);
      // Board never sets a Console cookie and never redirects the browser.
      for (const name of route.replies) {
        const value = reply.headers[name];
        if (value !== undefined) res.setHeader(name, value);
      }
      if (reply.statusCode === 401) unauthorized();
      // Relays the upstream status only; the response headers are the fixed set chosen above.
      res.statusCode = reply.statusCode ?? 502;
      reply.pipe(res);
    });
    if (route.method === 'GET') {
      // A Board read carries no body, whatever the page sent.
      req.resume();
      call.end();
    } else if (route.upload) {
      // Count the bytes too, so an upload without a Content-Length stops at the same limit.
      let received = 0;
      req.on('data', (chunk: Buffer) => {
        received += chunk.length;
        if (refused || received <= boardAttachmentLimit) return;
        refused = true;
        req.unpipe(call);
        call.destroy();
        if (res.headersSent) res.destroy();
        else tooLarge(res);
      });
      req.pipe(call);
    } else {
      req.pipe(call);
    }
  }

  // The browser cannot set headers on a WebSocket, so the credential comes from the same single validated
  // bearer (trusted-proxy), the server-held or pasted token (local development), or, in direct sign-in, a sandbox
  // session this server mints for a signed-in person. A replaced session is refused before any of them is used.
  async function terminalAnswer(req: IncomingMessage, tag: string | undefined): Promise<TerminalAnswer> {
    const check = tag === undefined ? 'current' : await checkSession(req, tag);
    if (check === 'changed') return 'session-changed';
    return check === 'current' ? terminalAuthorization(req) : undefined;
  }

  function terminalAuthorization(req: IncomingMessage): TerminalGrant | Promise<TerminalGrant | undefined> | undefined {
    if (credentials === 'trusted-proxy') {
      const authorization = headerValues(req, 'authorization');
      return authorization?.length === 1 && bearer.test(authorization[0])
        ? { authorization: authorization[0] }
        : undefined;
    }
    if (credentials === 'oidc') return directTerminalGrant(req);
    if (credentials === 'token-entry') {
      const token = tokens?.get(req);
      return token === undefined ? undefined : { authorization: `Bearer ${token}` };
    }
    return devToken === undefined ? undefined : { authorization: `Bearer ${devToken}` };
  }

  async function directTerminalGrant(req: IncomingMessage): Promise<TerminalGrant | undefined> {
    const token = await sessionToken!(req);
    if (token === undefined) return undefined;
    const personUntil = tokenClaims(token).expiresAtMs;
    if (personUntil !== undefined && personUntil <= Date.now()) return undefined;
    const sandbox = await mintSandboxSession(terminalUpstream!, sandboxApiKey!);
    return {
      authorization: `Bearer ${sandbox.token}`,
      // The socket lives no longer than the shorter of the person's sign-in and the sandbox session.
      untilMs: Math.min(sandbox.expiresAtMs, personUntil ?? sandbox.expiresAtMs),
      // The page never chooses a credential, so a bearer smuggled in a subprotocol never reaches the gateway.
      dropProtocol: true,
      live: async () => (await sessionToken!(req)) !== undefined,
    };
  }

  async function tokenRoute(req: IncomingMessage, res: ServerResponse) {
    if (req.method !== 'POST' && req.method !== 'DELETE') return res.writeHead(405, { Allow: 'POST, DELETE' }).end();
    if (!sameOrigin(req)) return res.writeHead(403).end();
    if (req.method === 'DELETE') return res.writeHead(204, { 'Set-Cookie': tokens!.forget(req) }).end();
    let token: unknown;
    try {
      token = ((await readJson(req, 16 * 1024)) as { token?: unknown } | null)?.token;
    } catch {
      return res.writeHead(400).end();
    }
    const cookie = typeof token === 'string' ? tokens!.save(req, token.trim()) : undefined;
    if (cookie === undefined) {
      return refuse(res, 400, 'invalid_argument', 'Paste a Board access token.', 'token-required');
    }
    res.writeHead(204, { 'Set-Cookie': cookie }).end();
  }

  return {
    // Forwards only the terminal WebSocket upgrade. Returns false for any other path so the caller keeps
    // its own upgrade handling, for example the Vite reload socket.
    upgrade(req: IncomingMessage, socket: Duplex, head: Buffer): boolean {
      if (!boardTerminalTarget(req.url)) return false;
      if (!terminalForwarded || !terminalUpstream) {
        socket.once('error', () => socket.destroy());
        socket.end('HTTP/1.1 503 Service Unavailable\r\nConnection: close\r\nContent-Length: 0\r\n\r\n');
        return true;
      }
      return forwardTerminalUpgrade(
        { upstream: terminalUpstream, authorization: terminalAnswer, sameOrigin },
        req,
        socket,
        head,
      );
    },
    // Returns false for any request that is not a Board path so the caller can keep its own routing.
    handle(req: IncomingMessage, res: ServerResponse): boolean {
      const target = req.url ?? '';
      if (target === boardStatusPath) {
        if (req.method !== 'GET') res.writeHead(405, { Allow: 'GET' }).end();
        else {
          status(req).then(
            (current) => res.writeHead(200, { 'Content-Type': 'application/json' }).end(JSON.stringify(current)),
            () => refuse(res, 502, 'unavailable', 'The Console sign-in service did not answer.', 'unavailable'),
          );
        }
        return true;
      }
      if (target === boardTokenPath && credentials === 'token-entry' && tokens) {
        void tokenRoute(req, res);
        return true;
      }
      const route = boardPaths.has(target)
        ? rpcRoute(target.slice(boardServiceName.length + 2))
        : target.startsWith(boardRestPrefix)
          ? boardRestRoute(target)
          : undefined;
      if (!route) {
        if (!target.startsWith(boardRestPrefix)) return false;
        res.writeHead(404).end();
        return true;
      }
      if (req.method !== 'POST') {
        res.writeHead(405, { Allow: 'POST' }).end();
        return true;
      }
      if (!sameOrigin(req)) {
        res.writeHead(403).end();
      } else if (state === 'not-configured' || !upstream) {
        refuse(res, 503, 'unavailable', 'Board is not configured for this Console.', 'not-configured');
      } else if (state === 'credential-unavailable') {
        refuse(res, 503, 'unavailable', 'This Console has no Board credential configured.', 'credential-unavailable');
      } else {
        admit(req, res, upstream, route);
      }
      return true;
    },
  };
}

export function isBoardRequest(target: string) {
  return (
    target === boardStatusPath ||
    target === boardTokenPath ||
    boardPaths.has(target) ||
    target.startsWith(boardRestPrefix)
  );
}

// A Board call must come from the Console page itself: one Origin equal to the Console origin, one Host naming
// the Console, and no Sec-Fetch-Site other than same-origin, so a cross-site page and a same-site page on
// another origin are both refused. The gateway checks Host independently of the Console listener. A caller that
// authenticates with its own token may leave Origin out, because no other site can make a browser attach that token.
export function consolePageRequest(origin: string, namesItself: (req: IncomingMessage) => boolean = () => false) {
  const { host } = new URL(origin);
  return (req: IncomingMessage) => {
    const site = headerValues(req, 'sec-fetch-site');
    const origins = headerValues(req, 'origin');
    return (
      (origins ? origins.length === 1 && origins[0] === origin : namesItself(req)) &&
      matchesHost(req, host) &&
      (site === undefined || (site.length === 1 && site[0] === 'same-origin'))
    );
  };
}

// The local Compose Console forwards with one static token from its own environment. The token never reaches
// the page, and the Console only calls this after its own session check and for same-origin requests.
export function localBoardGateway(env: NodeJS.ProcessEnv, origin: string, nats?: BoardNats) {
  const devToken = env.TROGONAI_BOARD_DEV_TOKEN || undefined;
  if (devToken !== undefined && !/^[\x21-\x7e]{16,}$/.test(devToken)) {
    throw new RelayStartupError('TROGONAI_BOARD_DEV_TOKEN must be at least 16 printable characters.');
  }
  const entry = env.TROGONAI_BOARD_TOKEN_ENTRY;
  if (entry !== undefined && entry !== 'local-development') {
    throw new RelayStartupError('TROGONAI_BOARD_TOKEN_ENTRY must be local-development or unset.');
  }
  if (entry !== undefined && devToken !== undefined) {
    throw new RelayStartupError('Set either TROGONAI_BOARD_DEV_TOKEN or TROGONAI_BOARD_TOKEN_ENTRY, not both.');
  }
  return boardGateway({
    upstream: boardUpstream(env.TROGONAI_BOARD_UPSTREAM_URL),
    nats,
    terminalUpstream: boardTerminalUpstream(env.TROGONAI_BOARD_TERMINAL_UPSTREAM_URL),
    credentials: entry === undefined ? 'dev-token' : 'token-entry',
    devToken,
    tokens: entry === undefined ? undefined : boardTokenStore(),
    sameOrigin: consolePageRequest(origin),
  });
}
