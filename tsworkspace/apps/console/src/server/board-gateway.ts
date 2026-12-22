import { request as httpRequest, type IncomingMessage, type ServerResponse } from 'node:http';
import { request as httpsRequest } from 'node:https';
import type { Duplex } from 'node:stream';

import { boardTerminalPath, forwardTerminalUpgrade } from './board-terminal.ts';
import { RelayStartupError } from './provider-relay.ts';

export const boardServiceName = 'trogonai.board.v1alpha1.BoardService';
export const boardStatusPath = '/board/status';

// Every unary and streaming method of trogonai.board.v1alpha1.BoardService. The test beside this file compares the
// list with the generated service descriptor in both directions, so a method added to the proto fails the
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
  'NarrowHandle',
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

export type BoardCredentials = 'trusted-proxy' | 'oidc' | 'dev-token';
export type BoardState = 'ready' | 'not-configured' | 'credential-unavailable';
// `terminal` is a separate capability: direct sign-in forwards Board calls, but has no sandbox credential to open
// the terminal WebSocket with yet, so the page must not offer terminal controls there.
export type BoardStatus = { state: BoardState; credentials: 'proxy' | 'server' | 'none'; terminal: boolean };

// The Board REST routes the channel inspector uses besides the RPC service: channel attachment upload and
// download, and the Slack external delivery records of a thread. The page always POSTs, so the Console origin
// check covers reads too, and the Console server calls the Board route with its own method.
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
  if (kind === 'threads' && parts.length === 4 && tail === 'external') {
    return {
      method: 'GET',
      path: `${base}/threads/${id}/external`,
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
const sessionTag = /^[A-Za-z0-9_-]+$/;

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

function tooLarge(res: ServerResponse) {
  res
    .writeHead(413, { 'Content-Type': 'application/json', Connection: 'close' })
    .end(JSON.stringify({ code: 'too_large', message: 'attachments are at most 4 MB' }));
}

export type BoardGatewayOptions = {
  upstream?: URL;
  // Serves the terminal WebSocket only. Defaults to `upstream` when unset.
  terminalUpstream?: URL;
  credentials: BoardCredentials;
  // Only the local development server holds a static Board token. A deployment never sets it.
  devToken?: string;
  // Direct sign-in holds the session in the relay, not in this server. This asks the relay for the signed-in
  // person's token, with only the browser's own cookie, or resolves undefined when there is no live session.
  // It rejects when the relay cannot answer. The token is attached to the Board call and never reaches the page.
  sessionToken?: (req: IncomingMessage) => Promise<string | undefined>;
  // The caller proves the request came from the Console page. Board calls are POST only.
  sameOrigin: (req: IncomingMessage) => boolean;
};

export function boardGateway(options: BoardGatewayOptions) {
  const { upstream, credentials, devToken, sessionToken, sameOrigin } = options;
  const terminalUpstream = options.terminalUpstream ?? upstream;
  const state: BoardState = !upstream
    ? 'not-configured'
    : (credentials === 'oidc' && !sessionToken) || (credentials === 'dev-token' && !devToken)
      ? 'credential-unavailable'
      : 'ready';
  // Matches the upgrade refusal below, so the page only offers a terminal this server can open.
  const terminalForwarded =
    credentials !== 'oidc' && !(credentials === 'dev-token' && !devToken) && terminalUpstream !== undefined;
  const status: BoardStatus = {
    state,
    credentials: state !== 'ready' ? 'none' : credentials === 'trusted-proxy' ? 'proxy' : 'server',
    terminal: state === 'ready' && terminalForwarded,
  };

  function forward(req: IncomingMessage, res: ServerResponse, target: URL, route: BoardRoute) {
    const headers: Record<string, string> = {};
    for (const name of route.headers) {
      const values = req.headersDistinct[name];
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
      const authorization = req.headersDistinct.authorization;
      if (authorization?.length !== 1 || !bearer.test(authorization[0])) {
        return refuse(res, 401, 'unauthenticated', 'Sign in to use Board.', 'sign-in-required');
      }
      headers.authorization = authorization[0];
      const tags = req.headersDistinct['trogonai-session'];
      if (tags) {
        if (tags.length !== 1 || !sessionTag.test(tags[0])) return res.writeHead(409).end();
        headers['board-session'] = tags[0];
      }
    } else if (credentials === 'oidc') {
      if (!sessionToken) return refuse(res, 503, 'unavailable', 'Board is not available.', 'credential-unavailable');
      const aborted = new AbortController();
      res.once('close', () => aborted.abort());
      sessionToken(req).then(
        (token) => {
          if (aborted.signal.aborted) return;
          if (token === undefined)
            return refuse(res, 401, 'unauthenticated', 'Sign in to use Board.', 'sign-in-required');
          dispatch(req, res, target, route, { ...headers, authorization: `Bearer ${token}` });
        },
        () => {
          if (!aborted.signal.aborted)
            refuse(res, 502, 'unavailable', 'The Board gateway did not answer.', 'unavailable');
        },
      );
      return;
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
    let refused = false;
    const fail = () => {
      if (refused) return;
      if (res.headersSent) res.destroy();
      else refuse(res, 502, 'unavailable', 'The Board gateway did not answer.', 'unavailable');
    };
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
  // bearer (trusted-proxy) or the server-held token (local development) as the HTTP calls.
  function terminalAuthorization(req: IncomingMessage): string | undefined {
    if (credentials !== 'trusted-proxy') return devToken === undefined ? undefined : `Bearer ${devToken}`;
    const authorization = req.headersDistinct.authorization;
    return authorization?.length === 1 && bearer.test(authorization[0]) ? authorization[0] : undefined;
  }

  return {
    status,
    // Forwards only the terminal WebSocket upgrade. Returns false for any other path so the caller keeps
    // its own upgrade handling, for example the Vite reload socket.
    upgrade(req: IncomingMessage, socket: Duplex, head: Buffer): boolean {
      if (req.url !== boardTerminalPath) return false;
      if (!terminalForwarded || !terminalUpstream) {
        socket.once('error', () => socket.destroy());
        socket.end('HTTP/1.1 503 Service Unavailable\r\nConnection: close\r\nContent-Length: 0\r\n\r\n');
        return true;
      }
      return forwardTerminalUpgrade(
        { upstream: terminalUpstream, authorization: terminalAuthorization, sameOrigin },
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
        else res.writeHead(200, { 'Content-Type': 'application/json' }).end(JSON.stringify(status));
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
        forward(req, res, upstream, route);
      }
      return true;
    },
  };
}

export function isBoardRequest(target: string) {
  return target === boardStatusPath || boardPaths.has(target) || target.startsWith(boardRestPrefix);
}

// A Board call must come from the Console page itself: one Origin equal to the Console origin, one Host naming
// the Console, and no Sec-Fetch-Site other than same-origin, so a cross-site page and a same-site page on
// another origin are both refused. The Console server also checks the loopback peer and Host before a request
// reaches the gateway; this guard repeats the Host check so it holds on its own.
export function consolePageRequest(origin: string) {
  const { host } = new URL(origin);
  return (req: IncomingMessage) => {
    const site = req.headersDistinct['sec-fetch-site'];
    return (
      req.headersDistinct.origin?.length === 1 &&
      req.headers.origin === origin &&
      req.headersDistinct.host?.length === 1 &&
      req.headers.host === host &&
      (site === undefined || (site.length === 1 && site[0] === 'same-origin'))
    );
  };
}

// The local Compose Console forwards with one static token from its own environment. The token never reaches
// the page, and the Console only calls this after its own session check and for same-origin requests.
export function localBoardGateway(env: NodeJS.ProcessEnv, origin: string) {
  const devToken = env.TROGONAI_BOARD_DEV_TOKEN || undefined;
  if (devToken !== undefined && !/^[\x21-\x7e]{16,}$/.test(devToken)) {
    throw new RelayStartupError('TROGONAI_BOARD_DEV_TOKEN must be at least 16 printable characters.');
  }
  return boardGateway({
    upstream: boardUpstream(env.TROGONAI_BOARD_UPSTREAM_URL),
    terminalUpstream: boardTerminalUpstream(env.TROGONAI_BOARD_TERMINAL_UPSTREAM_URL),
    credentials: 'dev-token',
    devToken,
    sameOrigin: consolePageRequest(origin),
  });
}
