// Exercise the Console public client over HTTPS. Keep Keycloak and Console cookies separate.
import { readFileSync } from 'node:fs';
import { request } from 'node:https';
import { parseEnv } from 'node:util';

import { prepareIssuer, issuerURL } from './prepare-issuer.mjs';
import { ownerUsername } from './realm.mjs';

const { TROGONAI_DEMO_PASSWORD } = parseEnv(readFileSync(new URL('./keycloak-demo.env', import.meta.url), 'utf8'));
if (!TROGONAI_DEMO_PASSWORD) throw new Error('Missing local Keycloak demo password');

const checkProject = /^trogonai-provider-demo-check-[a-z0-9]+$/;

export function startIssuer() {
  if (!checkProject.test(process.env.COMPOSE_PROJECT_NAME)) throw new Error();
  prepareIssuer();
}

function send(url, ca, headers, body) {
  if (url.origin !== new URL(issuerURL()).origin) throw new Error('Unexpected issuer origin');
  return new Promise((resolve, reject) => {
    const req = request(
      url,
      {
        method: body ? 'POST' : 'GET',
        headers,
        ca,
        agent: false,
        family: 4,
        lookup: (_host, _options, done) => done(null, '127.0.0.1', 4),
        signal: AbortSignal.timeout(15000),
      },
      (res) => {
        let text = '';
        res.on('data', (chunk) => {
          text += chunk;
        });
        res.once('error', reject);
        res.once('end', () => resolve({ text, status: res.statusCode, headers: res.headers }));
      },
    );
    req.once('error', reject);
    req.end(body);
  });
}

async function begin(call, origin, fields = {}) {
  const start = await call('/auth/login', '', fields, 303);
  const url = new URL(start.location);
  const params = url.searchParams;
  if (
    params.get('code_challenge_method') !== 'S256' ||
    params.get('prompt') !== (fields.prompt ?? null) ||
    params.has('max_age') ||
    params.get('redirect_uri') !== origin + '/auth/callback' ||
    !start.binding
  )
    throw new Error('Expected the Console public client and login binding');
  return { url, binding: start.binding };
}

function loginAction(form) {
  const action = /<form\b[^>]*\baction="([^"]+)"/i.exec(form.text)?.[1]?.replaceAll('&amp;', '&');
  if (form.status !== 200 || !action) throw new Error('Expected the Keycloak login form, got HTTP ' + form.status);
  return new URL(action);
}

function issuerCookies(response) {
  const cookies = response.headers['set-cookie']?.map((value) => value.split(';')[0]).join('; ');
  if (!cookies) throw new Error('Expected Keycloak cookies');
  return cookies;
}

async function interactiveLogin(call, ca, origin, user) {
  if (user !== ownerUsername && !(user === 'other' && checkProject.test(process.env.COMPOSE_PROJECT_NAME)))
    throw new Error('Unexpected local demo user');
  const { url, binding } = await begin(call, origin);
  const form = await send(url, ca, {});
  const action = loginAction(form);
  const cookies = issuerCookies(form);
  const result = await send(
    action,
    ca,
    {
      'Content-Type': 'application/x-www-form-urlencoded',
      Cookie: cookies,
      Origin: url.origin,
    },
    new URLSearchParams({ username: user, password: TROGONAI_DEMO_PASSWORD }).toString(),
  );
  return { session: await complete(call, origin, user, binding, result), result };
}

async function complete(call, origin, user, binding, result) {
  if (result.status !== 302 || !result.headers.location)
    throw new Error('Expected Keycloak authorization response, got HTTP ' + result.status);
  const target = new URL(result.headers.location);
  if (target.origin !== origin || target.pathname !== '/auth/callback' || !target.searchParams.has('code'))
    throw new Error('Expected a Console authorization code');
  const callback = () => call(target.pathname + target.search, binding, undefined, 303);
  const reply = await callback();
  if (user !== ownerUsername) {
    if (reply.binding || reply.location !== '/provider-settings?view=personal&signin=denied')
      throw new Error('Expected a different signed-in person to be denied');
    await call('/auth/session', binding, {}, 401);
    return binding;
  }
  if (!reply.binding || reply.binding === binding || reply.location !== '/provider-settings?view=personal')
    throw new Error('Expected a rotated operator session after sign-in');
  const replay = await callback();
  if (replay.binding || replay.location !== '/provider-settings?view=personal&signin=denied')
    throw new Error('Expected the login callback to be single-use');
  await call('/auth/session', binding, {}, 401);
  await call('/auth/session', reply.binding, {}, 204);
  return reply.binding;
}

export async function signIn(call, ca, origin, user = ownerUsername) {
  return (await interactiveLogin(call, ca, origin, user)).session;
}

async function signOut(call, session) {
  await call('/auth/logout', session, {}, 204);
  await call('/auth/session', session, {}, 401);
}

export async function verifySingleSignOn(call, ca, origin, user = ownerUsername) {
  const first = await interactiveLogin(call, ca, origin, user);
  if (user === ownerUsername) await signOut(call, first.session);

  // Only Keycloak receives the issuer cookies. This request must return a code
  // directly, without submitting another form.
  const headers = { Cookie: issuerCookies(first.result) };
  const start = await begin(call, origin);
  const result = await send(start.url, ca, headers);
  const resumed = await complete(call, origin, user, start.binding, result);
  if (user !== ownerUsername) return resumed;

  await call('/auth/session', first.session, {}, 401);
  await signOut(call, resumed);
  const switchAccount = await begin(call, origin, { prompt: 'login' });
  try {
    loginAction(await send(switchAccount.url, ca, headers));
  } finally {
    await signOut(call, switchAccount.binding);
  }
}
