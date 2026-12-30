import { Code, ConnectError } from '@connectrpc/connect';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { Browser } from '../../board/acceptance/gateways';
import { membershipClient } from '../membership-client';
import { rosterClient } from '../roster-client';
import { prepareChannel } from './channel-readers';

const OWNER = 'owner.example';
const PROJECT = 'shop';
const TEAM = 'checkout';
const AGENT = 'sol';
const sessionHeader = 'TrogonAI-Session';

interface Stack {
  console: string;
  issuer: string;
  control: string;
}

const rawFetch = globalThis.fetch.bind(globalThis);

function acceptanceStack(): Stack {
  const description = process.env.TROGONAI_TEAMS_ACCEPTANCE_STACK;
  if (!description)
    throw new Error('Run this suite with the Teams acceptance check, which starts the services it needs.');
  return JSON.parse(description) as Stack;
}

function redirect(response: Response, expected: string): URL {
  const location = response.headers.get('location');
  if (![302, 303].includes(response.status) || !location?.startsWith(expected)) {
    throw new Error(`expected a redirect to ${expected}, got ${response.status}`);
  }
  return new URL(location, response.url);
}

// Signs the subject in at the issuer and returns where it sends the browser back. No Console cookies leave this suite.
async function approve(authorize: URL, subject: string, callback: string): Promise<URL> {
  authorize.searchParams.set('login_hint', subject);
  return redirect(await rawFetch(authorize, { redirect: 'manual' }), `${callback}?`);
}

async function outcome<T>(call: Promise<T>): Promise<T | string> {
  try {
    return await call;
  } catch (error) {
    if (error instanceof ConnectError) return Code[error.code];
    throw error;
  }
}

async function control(stack: Stack, action: 'replace' | 'revoke' | 'archive' | 'reopen') {
  const response = await rawFetch(`${stack.control.replace(/\/$/, '')}/${action}`, { method: 'POST' });
  expect(response.status).toBe(204);
  expect(response.headers.getSetCookie()).toHaveLength(0);
  await response.body?.cancel();
}

function useConsoleFetch(browser: Browser) {
  // Keep the jsdom document; only route Connect through this browser's cookie jar.
  expect(window.location.origin).toBe(new URL(browser.origin).origin);
  vi.stubGlobal('fetch', (url: string | URL, init?: RequestInit) => browser.fetch(url, init));
}

async function signIn(stack: Stack, browser = new Browser(stack.console), subject = OWNER) {
  const login = await browser.fetch(`${stack.console}/auth/login`, { method: 'POST' });
  const authorize = redirect(login, `${stack.issuer}/authorize?`);
  const callback = await approve(authorize, subject, `${stack.console}/auth/callback`);
  redirect(await browser.fetch(callback), '/');

  const session = await browser.fetch(`${stack.console}/auth/session`, { method: 'POST' });
  expect(session.status).toBe(204);
  expect(await session.text()).toBe('');
  const ttl = session.headers.get('x-trogonai-session-seconds');
  expect(ttl).toMatch(/^[1-9]\d{0,3}$/);
  expect(Number(ttl)).toBeLessThanOrEqual(3600);
  const tag = session.headers.get('trogonai-session');
  if (!tag || !/^[A-Za-z0-9_-]{43}$/.test(tag)) throw new Error('Missing session tag');

  const page = await browser.fetch(`${stack.console}/teams`);
  expect(page.status).toBe(200);
  expect(await page.text()).toContain('name="trogonai-console-sign-in" content="required"');

  return { browser, tag };
}

afterEach(() => {
  vi.unstubAllGlobals();
});

describe('teams through Console against real services', () => {
  const stack = acceptanceStack();

  it('retains the roster across host replacement and denies access after Project revocation', async () => {
    const { browser, tag: original } = await signIn(stack);
    const { tag } = await signIn(stack, browser);
    expect(original === tag).toBe(false);
    const member = await signIn(stack, new Browser(stack.console), 'member.example');
    const asOwner = () => {
      useConsoleFetch(browser);
      return tag;
    };
    const asMember = () => {
      useConsoleFetch(member.browser);
      return member.tag;
    };
    asOwner();
    const membership = membershipClient(tag);
    const roster = rosterClient(tag);

    const created = await membership.createTeam({ project: PROJECT, teamId: TEAM });
    expect(created).toMatchObject({ project: PROJECT, teamId: TEAM, revision: 1n, members: [] });
    expect(created.tenant).toBeTruthy();

    // A page using an earlier session cannot write using the replacement cookie.
    const stale = membershipClient(original);
    const initial = {
      project: PROJECT,
      teamId: TEAM,
      tenant: created.tenant,
      agentId: AGENT,
      expectedRevision: 1n,
      expectedMembers: [],
    };
    expect(await outcome(stale.addMember(initial))).toBe('Unauthenticated');
    expect(await roster(PROJECT, TEAM, AbortSignal.timeout(15_000))).toEqual(created);

    const withSol = await membership.addMember(initial);
    expect(withSol).toEqual({
      tenant: created.tenant,
      project: PROJECT,
      teamId: TEAM,
      revision: 2n,
      members: [AGENT],
    });

    const channel = await prepareChannel(asOwner, asMember);
    await control(stack, 'replace');
    await channel.afterReplacement();
    asOwner();
    expect(await roster(PROJECT, TEAM, AbortSignal.timeout(15_000))).toEqual(withSol);

    const emptied = await membership.removeMember({
      project: PROJECT,
      teamId: TEAM,
      tenant: created.tenant,
      agentId: AGENT,
      expectedRevision: 2n,
      expectedMembers: [AGENT],
    });
    expect(emptied).toEqual({
      tenant: created.tenant,
      project: PROJECT,
      teamId: TEAM,
      revision: 3n,
      members: [],
    });

    expect(
      await outcome(
        membership.addMember({
          project: PROJECT,
          teamId: TEAM,
          tenant: created.tenant,
          agentId: AGENT,
          expectedRevision: 2n,
          expectedMembers: [],
        }),
      ),
    ).toBe('Aborted');
    expect(await roster(PROJECT, TEAM, AbortSignal.timeout(15_000))).toEqual(emptied);

    await channel.revokeWhileReading(() => control(stack, 'revoke'));
    await channel.afterRevocation();
    asOwner();
    const stillSignedIn = await browser.fetch(`${stack.console}/auth/session`, { method: 'POST' });
    expect(stillSignedIn.status).toBe(204);
    expect(stillSignedIn.headers.get(sessionHeader) === tag).toBe(true);
    await stillSignedIn.body?.cancel();

    expect(await outcome(roster(PROJECT, TEAM, AbortSignal.timeout(15_000)))).toBe('PermissionDenied');
    expect(
      await outcome(
        membership.addMember({
          project: PROJECT,
          teamId: TEAM,
          tenant: created.tenant,
          agentId: AGENT,
          expectedRevision: 3n,
          expectedMembers: [],
        }),
      ),
    ).toBe('PermissionDenied');

    await control(stack, 'archive');
    const remainingReader = rosterClient(asMember());
    expect(await outcome(remainingReader(PROJECT, TEAM, AbortSignal.timeout(15_000)))).toBe('PermissionDenied');
    await channel.whileArchived();

    // Reopening restores the member's access without reinstating the revoked administrator.
    await control(stack, 'reopen');
    asMember();
    expect(await remainingReader(PROJECT, TEAM, AbortSignal.timeout(15_000))).toEqual(emptied);
    await channel.afterRevocation();
    asOwner();
    expect(await outcome(roster(PROJECT, TEAM, AbortSignal.timeout(15_000)))).toBe('PermissionDenied');
  });
});
