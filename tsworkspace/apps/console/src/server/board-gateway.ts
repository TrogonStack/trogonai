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

const bearer = /^Bearer [A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+$/i;
const sessionTag = /^[A-Za-z0-9_-]+$/;
const forwarded = ['accept', 'content-type', 'content-length', 'connect-protocol-version', 'connect-timeout-ms'];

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

  function forward(req: IncomingMessage, res: ServerResponse, target: URL, method: string) {
    const headers: Record<string, string> = {};
    for (const name of forwarded) {
      const values = req.headersDistinct[name];
      if (!values) continue;
      if (values.length !== 1) return res.writeHead(400).end();
      headers[name] = values[0];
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
          dispatch(req, res, target, method, { ...headers, authorization: `Bearer ${token}` });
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
    dispatch(req, res, target, method, headers);
  }

  function dispatch(
    req: IncomingMessage,
    res: ServerResponse,
    target: URL,
    method: string,
    headers: Record<string, string>,
  ) {
    const send = target.protocol === 'https:' ? httpsRequest : httpRequest;
    const call = send({
      hostname: target.hostname.replace(/^\[|\]$/g, ''),
      port: target.port || (target.protocol === 'https:' ? 443 : 80),
      method: 'POST',
      path: `/${boardServiceName}/${method}`,
      headers,
      agent: false,
      signal: longLived.has(method) ? undefined : AbortSignal.timeout(75_000),
    });
    const fail = () => {
      if (res.headersSent) res.destroy();
      else refuse(res, 502, 'unavailable', 'The Board gateway did not answer.', 'unavailable');
    };
    req.once('error', () => call.destroy());
    res.once('close', () => call.destroy());
    call.once('error', fail);
    call.once('response', (reply) => {
      reply.once('error', fail);
      // Board never sets a Console cookie and never redirects the browser.
      const type = reply.headers['content-type'];
      if (type !== undefined) res.setHeader('content-type', type);
      // Relays the upstream status only; the response headers are the fixed set chosen above.
      res.statusCode = reply.statusCode ?? 502;
      reply.pipe(res);
    });
    req.pipe(call);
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
      if (!boardPaths.has(target)) return false;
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
        forward(req, res, upstream, target.slice(boardServiceName.length + 2));
      }
      return true;
    },
  };
}

export function isBoardRequest(target: string) {
  return target === boardStatusPath || boardPaths.has(target);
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
