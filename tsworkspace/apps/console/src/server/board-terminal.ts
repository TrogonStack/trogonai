import { request as httpRequest, type IncomingMessage } from 'node:http';
import { request as httpsRequest } from 'node:https';
import { Transform, type Duplex } from 'node:stream';

// The only path the Console server upgrades. Everything else on an upgrade request is refused, so the
// forwarding stays default-closed like the Board RPC allowlist.
export const boardTerminalPath = '/v1/ws';

// A browser cannot set headers on a WebSocket, so the page names the session it shows in the one query parameter this
// path takes. The tag is not a credential, and it stops here: the upstream path never carries it.
const terminalTarget = /^\/v1\/ws(?:\?session=([A-Za-z0-9_-]{1,256}))?$/;

export function boardTerminalTarget(url: string | undefined): { sessionTag?: string } | undefined {
  const match = terminalTarget.exec(url ?? '');
  return match ? { sessionTag: match[1] } : undefined;
}

// The one credential the upstream receives. The page never supplies it: trusted-proxy mode takes the one validated
// bearer the proxy sent, local development takes the server-held token, and direct sign-in mints a sandbox session.
export type TerminalGrant = {
  authorization: string;
  // When set, the socket closes at this time (milliseconds since the epoch), so it never outlives its credential.
  untilMs?: number;
  // Drop the page's Sec-WebSocket-Protocol, which the sandbox gateway would otherwise read as a credential.
  dropProtocol?: boolean;
  // Whether the sign-in that opened the socket still stands. When set, the socket closes once it does not.
  live?: () => Promise<boolean>;
};

// How often an open socket is checked against the sign-in that opened it, so one that only shows output closes too.
export const terminalRecheckMs = 15_000;

// Undefined when the caller has no credential, 'session-changed' when the tab shows a session that was replaced.
export type TerminalAnswer = TerminalGrant | 'session-changed' | undefined;

export type BoardTerminalOptions = {
  upstream: URL;
  // Rejects when a credential could not be obtained or the session could not be checked.
  authorization: (req: IncomingMessage, sessionTag: string | undefined) => Promise<TerminalAnswer>;
  // The caller proves the upgrade came from the Console page.
  sameOrigin: (req: IncomingMessage) => boolean;
};

function refuse(socket: Duplex, status: number, reason: string) {
  if (socket.destroyed) return;
  socket.end(`HTTP/1.1 ${status} ${reason}\r\nConnection: close\r\nContent-Length: 0\r\n\r\n`);
}

function single(req: IncomingMessage, name: string): string | undefined {
  const values = req.headersDistinct[name];
  return values?.length === 1 ? values[0] : undefined;
}

// Returns true when the request is for the terminal path, whether it was forwarded or refused, so the caller
// can leave every other upgrade (for example the Vite reload socket) to its own handler.
export function forwardTerminalUpgrade(
  options: BoardTerminalOptions,
  req: IncomingMessage,
  socket: Duplex,
  head: Buffer,
): boolean {
  const target = boardTerminalTarget(req.url);
  if (!target) return false;
  socket.once('error', () => socket.destroy());
  if (req.method !== 'GET' || single(req, 'upgrade')?.toLowerCase() !== 'websocket') {
    refuse(socket, 400, 'Bad Request');
    return true;
  }
  if (!options.sameOrigin(req)) {
    refuse(socket, 403, 'Forbidden');
    return true;
  }
  const key = single(req, 'sec-websocket-key');
  const version = single(req, 'sec-websocket-version');
  if (!key || !version) {
    refuse(socket, 400, 'Bad Request');
    return true;
  }
  options.authorization(req, target.sessionTag).then(
    (answer) =>
      answer === 'session-changed'
        ? refuse(socket, 409, 'Conflict')
        : connect(options, req, socket, head, key, version, answer),
    () => refuse(socket, 502, 'Bad Gateway'),
  );
  return true;
}

function connect(
  options: BoardTerminalOptions,
  req: IncomingMessage,
  socket: Duplex,
  head: Buffer,
  key: string,
  version: string,
  grant: TerminalGrant | undefined,
) {
  if (socket.destroyed) return;
  if (grant === undefined) return refuse(socket, 401, 'Unauthorized');
  if (grant.untilMs !== undefined && grant.untilMs <= Date.now()) return refuse(socket, 401, 'Unauthorized');
  // Cookies, forwarding headers and extensions never cross. Only the handshake headers and the credential do.
  const headers: Record<string, string> = {
    connection: 'Upgrade',
    upgrade: 'websocket',
    'sec-websocket-key': key,
    'sec-websocket-version': version,
    authorization: grant.authorization,
  };
  const protocol = single(req, 'sec-websocket-protocol');
  if (protocol && !grant.dropProtocol) headers['sec-websocket-protocol'] = protocol;
  const origin = single(req, 'origin');
  if (origin) headers.origin = origin;

  const { upstream } = options;
  const send = upstream.protocol === 'https:' ? httpsRequest : httpRequest;
  const call = send({
    hostname: upstream.hostname.replace(/^\[|\]$/g, ''),
    port: upstream.port || (upstream.protocol === 'https:' ? 443 : 80),
    method: 'GET',
    path: boardTerminalPath,
    headers,
    agent: false,
  });
  const pendingDeadline =
    grant.untilMs === undefined
      ? undefined
      : setTimeout(
          () => {
            call.destroy();
            refuse(socket, 401, 'Unauthorized');
          },
          Math.min(grant.untilMs - Date.now(), 2 ** 31 - 1),
        );
  const fail = () => {
    if (pendingDeadline) clearTimeout(pendingDeadline);
    call.destroy();
    refuse(socket, 502, 'Bad Gateway');
  };
  call.once('error', fail);
  call.once('response', (reply) => {
    if (pendingDeadline) clearTimeout(pendingDeadline);
    // The upstream declined the upgrade. Relay only the status, never its headers or body.
    reply.resume();
    refuse(socket, reply.statusCode && reply.statusCode >= 400 ? reply.statusCode : 502, 'Upgrade Refused');
  });
  call.once('upgrade', (reply, upstreamSocket, upstreamHead) => {
    if (pendingDeadline) clearTimeout(pendingDeadline);
    call.off('error', fail);
    const close = () => {
      clearTimeout(deadline);
      clearInterval(recheck);
      socket.destroy();
      upstreamSocket.destroy();
    };
    // setTimeout holds at most about 24.8 days; a longer credential is closed then and the page reattaches.
    const deadline =
      grant.untilMs === undefined
        ? undefined
        : setTimeout(close, Math.min(Math.max(grant.untilMs - Date.now(), 0), 2 ** 31 - 1));
    const { live } = grant;
    // Not knowing is an answer too: a socket nobody can vouch for closes, and the page can attach again.
    const stands = async () => {
      if (await live!().catch(() => false)) return true;
      close();
      return false;
    };
    const recheck = live && setInterval(() => void stands(), terminalRecheckMs);
    // Input waits for the check, so nothing typed after the sign-in ended reaches the shell.
    const input =
      live &&
      new Transform({
        transform: (chunk, _encoding, done) =>
          void stands().then((standing) => (standing ? done(null, chunk) : undefined)),
      });
    socket.once('error', close);
    upstreamSocket.once('error', close);
    socket.once('close', close);
    upstreamSocket.once('close', close);
    let handshake = 'HTTP/1.1 101 Switching Protocols\r\n';
    for (let index = 0; index < reply.rawHeaders.length; index += 2) {
      const name = reply.rawHeaders[index];
      if (/^set-cookie2?$/i.test(name)) continue;
      handshake += `${name}: ${reply.rawHeaders[index + 1]}\r\n`;
    }
    socket.write(`${handshake}\r\n`);
    if (upstreamHead.length) socket.write(upstreamHead);
    if (head.length) socket.unshift(head);
    if (input) socket.pipe(input).pipe(upstreamSocket);
    else socket.pipe(upstreamSocket);
    upstreamSocket.pipe(socket);
  });
  call.end();
}
