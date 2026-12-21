import { createHash } from 'node:crypto';
import { once } from 'node:events';
import type { IncomingMessage } from 'node:http';
import { get } from 'node:https';
import type { TLSSocket } from 'node:tls';

import { matchesProviderPage } from './provider-console.ts';

// Validate each local service with the deployment CA before pinning its leaf in Chrome.
async function verifiedLeaf(url: URL, ca: Buffer, accepts: (page: string) => boolean) {
  const request = get(url, {
    ca,
    family: 4,
    agent: false,
    lookup: (_host, _options, done) => done(null, '127.0.0.1', 4),
    signal: AbortSignal.timeout(5000),
  });
  const [response] = (await once(request, 'response')) as [IncomingMessage];
  const certificate = (response.socket as TLSSocket).getPeerX509Certificate();
  let page = '';
  for await (const part of response) {
    page += part;
    if (page.length > 256 * 1024) throw new Error('Oversized service response');
  }
  if (!certificate || response.statusCode !== 200 || !accepts(page)) throw new Error('Unexpected local service');
  const key = certificate.publicKey.export({ type: 'spki', format: 'der' });
  return createHash('sha256').update(key).digest('base64');
}

export async function consolePins(page: string, ca: Buffer, mode: 'relay' | 'local', port = '18447') {
  const url = new URL(page);
  if (url.protocol !== 'https:' || url.hostname !== 'localhost' || url.username || url.password)
    throw new Error('Invalid Console URL');
  const consolePin = await verifiedLeaf(url, ca, (html) => matchesProviderPage(html, mode));
  if (mode === 'relay') return consolePin;
  if (!/^[1-9]\d{3,4}$/.test(port) || Number(port) < 1024 || Number(port) > 65535)
    throw new Error('Invalid sign-in port');
  const issuer = 'https://login.localhost:' + port + '/realms/trogonai';
  const discovery = new URL(issuer + '/.well-known/openid-configuration');
  const loginPin = await verifiedLeaf(discovery, ca, (doc) => JSON.parse(doc).issuer === issuer);
  return consolePin + ',' + loginPin;
}
