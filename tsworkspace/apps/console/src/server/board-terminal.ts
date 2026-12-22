import { request as httpRequest, type IncomingMessage } from 'node:http';
import { request as httpsRequest } from 'node:https';
import type { Duplex } from 'node:stream';

// The only path the Console server upgrades. Everything else on an upgrade request is refused, so the
// forwarding stays default-closed like the Board RPC allowlist.
export const boardTerminalPath = '/v1/ws';

export type BoardTerminalOptions = {
  upstream: URL;
  // The one credential header the upstream receives, or undefined when the caller has none. The page never
  // supplies it: trusted-proxy mode takes the one validated bearer the proxy sent, local development takes the
  // server-held token.
  authorization: (req: IncomingMessage) => string | undefined;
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
  if (req.url !== boardTerminalPath) return false;
  socket.once('error', () => socket.destroy());
  if (req.method !== 'GET' || single(req, 'upgrade')?.toLowerCase() !== 'websocket') {
    refuse(socket, 400, 'Bad Request');
    return true;
  }
  if (!options.sameOrigin(req)) {
    refuse(socket, 403, 'Forbidden');
    return true;
  }
  const authorization = options.authorization(req);
  if (authorization === undefined) {
    refuse(socket, 401, 'Unauthorized');
    return true;
  }
  const key = single(req, 'sec-websocket-key');
  const version = single(req, 'sec-websocket-version');
  if (!key || !version) {
    refuse(socket, 400, 'Bad Request');
    return true;
  }
  // Cookies, forwarding headers and extensions never cross. Only the handshake headers and the credential do.
  const headers: Record<string, string> = {
    connection: 'Upgrade',
    upgrade: 'websocket',
    'sec-websocket-key': key,
    'sec-websocket-version': version,
    authorization,
  };
  const protocol = single(req, 'sec-websocket-protocol');
  if (protocol) headers['sec-websocket-protocol'] = protocol;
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
  const fail = () => {
    call.destroy();
    refuse(socket, 502, 'Bad Gateway');
  };
  call.once('error', fail);
  call.once('response', (reply) => {
    // The upstream declined the upgrade. Relay only the status, never its headers or body.
    reply.resume();
    refuse(socket, reply.statusCode && reply.statusCode >= 400 ? reply.statusCode : 502, 'Upgrade Refused');
  });
  call.once('upgrade', (reply, upstreamSocket, upstreamHead) => {
    call.off('error', fail);
    const close = () => {
      socket.destroy();
      upstreamSocket.destroy();
    };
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
    if (head.length) upstreamSocket.write(head);
    socket.pipe(upstreamSocket);
    upstreamSocket.pipe(socket);
  });
  call.end();
  return true;
}
