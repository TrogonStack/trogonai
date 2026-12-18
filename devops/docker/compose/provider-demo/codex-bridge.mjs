import { createHash, randomBytes, randomUUID, timingSafeEqual } from 'node:crypto';
import { once } from 'node:events';
import { createServer } from 'node:http';
import { pipeline } from 'node:stream/promises';

const maxBytes = 256 * 1024;

function reject(res, status) {
  if (res.destroyed || res.headersSent) return res.destroy();
  const message =
    status === 403
      ? 'The worker needs Responses access to this model in the provider demo.'
      : status === 409
        ? 'Duplicate request. Check the gateway trace before trying again.'
        : 'TrogonAI could not stream this request.';
  res.writeHead(status, { 'Content-Type': 'application/json', 'Cache-Control': 'no-store' });
  res.end(JSON.stringify({ error: { message } }));
}

async function readBody(req) {
  const parts = [];
  let size = 0;
  for await (const chunk of req.iterator({ destroyOnReturn: false })) {
    size += chunk.length;
    if (size > maxBytes) return;
    parts.push(chunk);
  }
  return Buffer.concat(parts, size);
}

// Codex has an HTTP provider URL. Only the Compose worker can access the private gateway socket.
export async function startBridge({ model, forward }) {
  const token = randomBytes(32).toString('base64url');
  const expected = Buffer.from('Bearer ' + token);
  const keys = new Map();
  const server = createServer({ requestTimeout: 15000, headersTimeout: 10000 }, async (req, res) => {
    const controller = new AbortController();
    res.once('close', () => controller.abort());
    const signal = AbortSignal.any([controller.signal, AbortSignal.timeout(95_000)]);
    try {
      const headers = req.headersDistinct;
      const auth = Buffer.from(req.headers.authorization ?? '');
      if (
        headers.host?.length !== 1 ||
        req.headers.host !== authority ||
        headers.origin ||
        headers.cookie ||
        headers.authorization?.length !== 1 ||
        auth.length !== expected.length ||
        !timingSafeEqual(auth, expected)
      )
        return reject(res, 401);
      if (req.method !== 'POST' || req.url !== '/v1/responses') return reject(res, 404);
      if (
        headers['content-encoding'] ||
        headers['content-type']?.length !== 1 ||
        req.headers['content-type']?.split(';')[0].trim().toLowerCase() !== 'application/json'
      )
        return reject(res, 415);
      if (Number(req.headers['content-length']) > maxBytes) return reject(res, 413);
      const body = await readBody(req);
      if (!body) return reject(res, 413);
      let input;
      try {
        input = JSON.parse(new TextDecoder('utf-8', { fatal: true }).decode(body));
      } catch {
        return reject(res, 400);
      }
      if (input?.model !== model || input.stream !== true) return reject(res, 400);
      // Codex can repeat the same POST after a transport failure. Never mint a second claim for it.
      const digest = createHash('sha256').update(body).digest('hex');
      if (!keys.has(digest)) keys.set(digest, randomUUID());
      signal.throwIfAborted();
      const { status, stream } = await forward({ body, key: keys.get(digest), signal });
      if (status !== 200) {
        stream?.destroy();
        return reject(res, status >= 400 && status <= 599 ? status : 502);
      }
      res.writeHead(200, { 'Content-Type': 'text/event-stream', 'Cache-Control': 'no-store' });
      await pipeline(stream, res, { signal });
    } catch {
      reject(res, signal.aborted ? 504 : 502);
    }
  });
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
  const authority = '127.0.0.1:' + server.address().port;
  return {
    baseUrl: 'http://' + authority + '/v1',
    token,
    close: () =>
      new Promise((resolve) => {
        server.close(resolve);
        server.closeAllConnections();
      }),
  };
}
