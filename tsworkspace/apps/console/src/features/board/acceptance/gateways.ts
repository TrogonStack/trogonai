import { createHash, randomBytes } from 'node:crypto';
import dns from 'node:dns';

import { createClient } from '@connectrpc/connect';
import { createConnectTransport } from '@connectrpc/connect-web';
import { board } from '@trogonai/proto';

import type { BoardClient } from '../client';
import { boardRestPath } from '../rest';
import type { Person, Stack } from './stack';

// Has this process find the hosted Console on this host, as an ingress and public DNS would in a deployment.
export function resolveHosted({ hosted }: Stack) {
  const { hostname } = new URL(hosted);
  const lookup = dns.lookup;
  dns.lookup = ((name: string, ...rest: unknown[]) =>
    Reflect.apply(lookup, dns, [name === hostname ? '127.0.0.1' : name, ...rest])) as typeof dns.lookup;
}

// One browser profile: the cookies it holds for one origin.
export class Browser {
  private readonly jar = new Map<string, string>();

  constructor(readonly origin: string) {}

  get cookie() {
    return [...this.jar].map(([name, value]) => `${name}=${value}`).join('; ');
  }

  async fetch(url: string | URL, init: RequestInit = {}): Promise<Response> {
    const headers = new Headers(init.headers);
    if (this.jar.size > 0) headers.set('Cookie', this.cookie);
    headers.set('Origin', this.origin);
    const response = await fetch(url, { ...init, headers, redirect: 'manual' });
    for (const cookie of response.headers.getSetCookie()) {
      const [pair, ...attributes] = cookie.split(/; */);
      const split = pair.indexOf('=');
      if (attributes.some((attribute) => /^max-age=0$/i.test(attribute))) this.jar.delete(pair.slice(0, split));
      else this.jar.set(pair.slice(0, split), pair.slice(split + 1));
    }
    return response;
  }
}

export interface Identity {
  issuer: string;
  subject: string;
}

// One signed-in session of one person, seen through one gateway.
export interface SignIn {
  identity: Identity;
  tag: string;
  board: BoardClient;
  // The same unary read the page makes, naming `tag` as the session it shows.
  naming: (tag: string) => Promise<Response>;
  // What Board answers now when the page asks whether the worker of a thread's task is alive.
  liveRun: (boardId: string, threadId: string, signal?: AbortSignal) => Promise<unknown>;
}

function redirect(response: Response, expected: string): URL {
  const location = response.headers.get('location');
  if (![302, 303].includes(response.status) || !location?.startsWith(expected)) {
    throw new Error(`expected a redirect to ${expected}, got ${response.status} to ${location}`);
  }
  return new URL(location, response.url);
}

async function json<T>(response: Response): Promise<T> {
  if (response.status !== 200) throw new Error(`${response.url} answered ${response.status}`);
  return (await response.json()) as T;
}

// Signs `person` in at the issuer and returns where it sends the browser back to.
async function approve(authorize: URL, person: Person, callback: string): Promise<URL> {
  authorize.searchParams.set('login_hint', person.subject);
  return redirect(await fetch(authorize, { redirect: 'manual' }), `${callback}?`);
}

const sessionHeader = 'TrogonAI-Session';

function signedIn(origin: string, tag: string, identity: Identity, send: typeof fetch): SignIn {
  const transport = createConnectTransport({
    baseUrl: origin,
    useBinaryFormat: true,
    fetch: send,
    interceptors: [
      (next) => (request) => {
        request.header.set(sessionHeader, tag);
        return next(request);
      },
    ],
  });
  return {
    identity: { issuer: identity.issuer, subject: identity.subject },
    tag,
    board: createClient(board.BoardService, transport),
    naming: (named) =>
      send(`${origin}/${board.BoardService.typeName}/ListBoards`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json', 'Connect-Protocol-Version': '1', [sessionHeader]: named },
        body: '{}',
      }),
    liveRun: async (boardId, threadId, signal) =>
      json(
        await send(`${origin}${boardRestPath(boardId, 'threads', threadId, 'live-run')}`, {
          method: 'POST',
          headers: { [sessionHeader]: tag },
          signal,
        }),
      ),
  };
}

// Direct sign-in at the Console `browser` is on: the relay holds the session and gives Board the person's own token.
export async function throughConsole(
  stack: Stack,
  person: Person,
  browser = new Browser(stack.console),
): Promise<SignIn> {
  const login = await browser.fetch(`${browser.origin}/auth/login`, { method: 'POST' });
  const authorize = redirect(login, `${stack.issuer}/authorize?`);
  const callback = await approve(authorize, person, `${browser.origin}/auth/callback`);
  redirect(await browser.fetch(callback), '/');
  const status = await json<{ credentials: string; terminal: boolean; identity: Identity; sessionTag: string }>(
    await browser.fetch(`${browser.origin}/board/status`),
  );
  if (status.credentials !== 'session') throw new Error(`unexpected Board credentials ${status.credentials}`);
  return signedIn(browser.origin, status.sessionTag, status.identity, (url, init) =>
    browser.fetch(url as string, init),
  );
}

// The Console behind an ingress. This plays the ingress: it signs the person in and puts their token on each request.
export async function throughIngress(stack: Stack, person: Person): Promise<SignIn> {
  const { client, callback } = stack.ingress;
  const verifier = randomBytes(32).toString('base64url');
  const authorize = new URL(`${stack.issuer}/authorize`);
  authorize.search = new URLSearchParams({
    response_type: 'code',
    client_id: client,
    redirect_uri: callback,
    scope: 'openid',
    state: randomBytes(32).toString('base64url'),
    nonce: randomBytes(32).toString('base64url'),
    code_challenge: createHash('sha256').update(verifier).digest('base64url'),
    code_challenge_method: 'S256',
  }).toString();
  const code = (await approve(authorize, person, callback)).searchParams.get('code')!;
  const tokens = await fetch(`${stack.issuer}/token`, {
    method: 'POST',
    body: new URLSearchParams({
      grant_type: 'authorization_code',
      code,
      client_id: client,
      redirect_uri: callback,
      code_verifier: verifier,
    }),
  });
  const { id_token: token } = await json<{ id_token: string }>(tokens);
  const browser = new Browser(stack.proxied);
  const send: typeof fetch = (url, init) => {
    const headers = new Headers(init?.headers);
    headers.set('Authorization', `Bearer ${token}`);
    return browser.fetch(url as string, { ...init, headers });
  };
  const status = await json<{ credentials: string }>(await send(`${stack.proxied}/board/status`));
  if (status.credentials !== 'proxy') throw new Error(`unexpected Board credentials ${status.credentials}`);
  const session = await json<Identity & { sessionTag: string }>(await send(`${stack.proxied}/auth/session`));
  return signedIn(stack.proxied, session.sessionTag, session, send);
}

// A script that calls the hosted Console with an API token, from `browser` when it also holds a session there.
export function withApiToken(stack: Stack, token: string, browser?: Browser): BoardClient {
  const send: typeof fetch = (url, init) => {
    const headers = new Headers(init?.headers);
    headers.set('Authorization', `Bearer ${token}`);
    return browser ? browser.fetch(url as string, { ...init, headers }) : fetch(url, { ...init, headers });
  };
  const transport = createConnectTransport({ baseUrl: stack.hosted, useBinaryFormat: true, fetch: send });
  return createClient(board.BoardService, transport);
}

export const gateways = [
  { name: "the Console's direct sign-in", signIn: throughConsole },
  { name: 'the Console behind an ingress', signIn: throughIngress },
];
