import { createHash } from 'node:crypto';

import { headerValues, type ConsoleRequest, type ConsoleResponse } from './console-http.ts';
import type { ManagedLocal } from './managed-local.ts';

const settings = '/provider-settings?view=personal';
const callback = '/auth/callback';
const login = '/auth/login';
const logout = '/auth/logout';
export const sessionRoutes = new Set([login, callback, logout, '/auth/session']);
const opaque = /^[A-Za-z0-9_-]{43}$/;
const sessionName = '__Host-trogon_console';

function isSession(item: string) {
  return item.split('=', 1)[0].trim() === sessionName;
}

export function sessionCookie(header: string | undefined) {
  const pairs = header?.split(/;\s*/).filter(isSession);
  if (pairs?.length !== 1 || !pairs[0].startsWith(sessionName + '=')) return;
  if (opaque.test(pairs[0].slice(sessionName.length + 1))) return pairs[0];
}

export function requestCookie(req: ConsoleRequest) {
  const cookies = headerValues(req, 'cookie');
  return cookies?.length === 1 ? sessionCookie(cookies[0]) : undefined;
}

// The one name a direct sign-in has in page code, for sign-out, Board calls and the terminal alike. The relay issues a
// new random cookie at every sign-in, so a digest of it names the sign-in without giving the page the cookie.
export function sessionTag(req: ConsoleRequest) {
  const cookie = requestCookie(req);
  return cookie && createHash('sha256').update(`trogonai.console.board-session.v1\0${cookie}`).digest('base64url');
}

// A page names the session it shows. The cookie can belong to a newer one that another tab signed in.
export function namesAnotherSession(req: ConsoleRequest) {
  const tags = headerValues(req, 'trogonai-session');
  if (!tags || !req.headers.cookie?.split(/;\s*/).some(isSession)) return false;
  return tags.length !== 1 || tags[0] !== sessionTag(req);
}

export function consoleIssuer(value: unknown) {
  if (typeof value !== 'string' || !/^https:\/\/[^/?#@\s\\]+(?:\/[^?#\s\\]*)?$/.test(value))
    throw new Error('Invalid Console issuer');
  const issuer = new URL(value);
  if (value !== issuer.href && value !== issuer.origin) throw new Error('Noncanonical Console issuer');
  return value;
}

function authorizationLocation(location: string | null, issuer: string, origin: string, switchAccount: boolean) {
  if (!location || !location.startsWith('https://') || /[#\s\\]/.test(location)) return false;
  const target = new URL(location);
  const params = target.searchParams;
  return (
    target.origin === new URL(issuer).origin &&
    !target.username &&
    !target.password &&
    params.size === new Set(params.keys()).size &&
    params.get('redirect_uri') === origin + callback &&
    !!params.get('client_id') &&
    params.get('response_type') === 'code' &&
    params.get('scope') === 'openid' &&
    params.get('prompt') === (switchAccount ? 'login' : null) &&
    !params.has('max_age') &&
    params.get('code_challenge_method') === 'S256' &&
    ['state', 'nonce', 'code_challenge'].every((key) => opaque.test(params.get(key) ?? ''))
  );
}

function callbackBody(url: string, issuer: string) {
  if (url.length > 8192 || !url.startsWith(callback + '?') || url.includes('#')) return;
  const params = new URLSearchParams(url.slice(callback.length + 1));
  const code = params.get('code');
  const state = params.get('state');
  if (
    params.size === new Set(params.keys()).size &&
    [...params.keys()].every((key) => ['code', 'state', 'session_state', 'iss'].includes(key)) &&
    (!params.has('iss') || params.get('iss') === issuer) &&
    code &&
    /^[!-~]+$/.test(code) &&
    state &&
    opaque.test(state)
  )
    return new URLSearchParams({ code, state }).toString();
}

const sessionAttributes = ['Path=/', 'Secure', 'HttpOnly', 'SameSite=Lax'];

function checkedCookie(path: string, cookie: string | null) {
  if (!cookie) return;
  const [pair, ...attributes] = cookie.split(/; */);
  if (!pair.startsWith(sessionName + '=') || attributes.length !== sessionAttributes.length + 1) return;
  if (!sessionAttributes.every((attribute) => attributes.includes(attribute))) return;
  const age = attributes.find((attribute) => attribute.startsWith('Max-Age='));
  if (!age || !/^Max-Age=(0|[1-9]\d{0,3})$/.test(age)) return;
  const maxAge = age.slice('Max-Age='.length);
  const value = pair.slice(sessionName.length + 1);
  if (path === logout) return !value && maxAge === '0' ? cookie : undefined;
  if (opaque.test(value) && Number(maxAge) > 0 && Number(maxAge) <= (path === login ? 300 : 3600)) return cookie;
}

const lifetimeHeader = 'x-trogonai-session-seconds';

// The Rust backend owns session expiry, revocation and tenant membership.
// A syntactically valid cookie alone never authorizes a page or operation.
export async function checkSession(
  req: ConsoleRequest,
  lookup: (cookie: string, signal: AbortSignal) => Promise<Response>,
) {
  const cookie = sessionCookie(req.headers.cookie);
  if (headerValues(req, 'cookie')?.length !== 1 || !cookie) return { status: 401 } as const;
  try {
    const reply = await lookup(cookie, AbortSignal.timeout(10_000));
    await reply.body?.cancel();
    if (reply.status === 401 || reply.status === 403) return { status: reply.status } as const;
    const seconds = reply.headers.get(lifetimeHeader);
    if (
      reply.status !== 204 ||
      reply.headers.has('location') ||
      reply.headers.has('set-cookie') ||
      !seconds ||
      !/^(?:0|[1-9]\d{0,3})$/.test(seconds) ||
      Number(seconds) > 3600
    )
      return { status: 503 } as const;
    if (seconds === '0') return { status: 401 } as const;
    return { status: 204, seconds } as const;
  } catch {
    return { status: 503 } as const;
  }
}

export function localSession(req: ConsoleRequest, backend: ManagedLocal) {
  return checkSession(req, (cookie, signal) => backend.request('/auth/session', '', cookie, signal));
}

export function reportSession(
  req: ConsoleRequest,
  res: ConsoleResponse,
  session: Awaited<ReturnType<typeof checkSession>>,
) {
  if (session.status === 204) {
    res.setHeader(lifetimeHeader, session.seconds);
    const tag = sessionTag(req);
    if (tag) res.setHeader('TrogonAI-Session', tag);
  }
  res.writeHead(session.status).end();
}

export async function consoleSignIn(
  req: ConsoleRequest,
  res: ConsoleResponse,
  path: string,
  body: string,
  origin: string,
  issuer: string,
  backend: ManagedLocal,
) {
  const deny = () => res.writeHead(303, { Location: settings + '&signin=denied' }).end();
  const cookie = sessionCookie(req.headers.cookie);
  const switchAccount =
    path === login &&
    body === 'prompt=login' &&
    headerValues(req, 'content-type')?.length === 1 &&
    req.headers['content-type']?.split(';', 1)[0] === 'application/x-www-form-urlencoded';
  if (path === callback) {
    const fields = callbackBody(req.url ?? '', issuer);
    if (!cookie || req.method !== 'GET' || !fields) return deny();
    body = fields;
  } else if (req.method !== 'POST' || req.headers.origin !== origin || (body && !switchAccount)) {
    return res.writeHead(400).end();
  }
  if (path === '/auth/session') return reportSession(req, res, await localSession(req, backend));
  if (req.headers.cookie && !cookie && req.headers.cookie.split(/;\s*/).some(isSession))
    return res.writeHead(401).end();
  const reply = await backend.request(path, body, cookie, AbortSignal.timeout(25_000));
  await reply.body?.cancel();
  const location = reply.headers.get('location');
  const issued = reply.headers.get('set-cookie');
  if (path === callback && [400, 401, 403].includes(reply.status)) return deny();
  if (reply.status === 401 || reply.status === 403) return res.writeHead(reply.status).end();
  const setCookie = checkedCookie(path, issued);
  if (!setCookie) return res.writeHead(503).end();
  if (path === logout) {
    if (reply.status !== 204 || location !== null) return res.writeHead(503).end();
    return res.writeHead(204, { 'Set-Cookie': setCookie }).end();
  }
  if (
    reply.status !== 303 ||
    !location ||
    (path === login ? !authorizationLocation(location, issuer, origin, switchAccount) : location !== settings)
  )
    return res.writeHead(503).end();
  res.writeHead(303, { 'Set-Cookie': setCookie, Location: location }).end();
}
