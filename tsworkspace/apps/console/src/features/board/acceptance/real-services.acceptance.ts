import { randomUUID } from 'node:crypto';

import { Code, ConnectError } from '@connectrpc/connect';
import { board } from '@trogonai/proto';
import { afterAll, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';

import { TerminalSession, terminalBinding, terminalSocketUrl, type TerminalState } from '../channels/terminal';
import { newUlid } from '../ids';
import { Browser, gateways, resolveHosted, throughConsole, withApiToken, type SignIn } from './gateways';
import { AgentSandbox, consoleSocket, upgradeStatus } from './sandbox';
import { acceptanceStack, setWorker, type HeldRun, type Person } from './stack';

const stack = acceptanceStack();
const { owner, member, visitor } = stack.people;
const { READ, POST, LABEL, MANAGE, REACT } = board.Permission;
const everything = [READ, POST, LABEL, MANAGE, REACT];
const ownerGrant = 'owner-access';
const memberGrant = 'member-access';

let boardId: string;

// What a call gives back, or the code it is refused with, so both compare the same way.
async function outcome<T>(call: Promise<T>): Promise<T | string> {
  try {
    return await call;
  } catch (error) {
    if (error instanceof ConnectError) return Code[error.code];
    throw error;
  }
}

const post = (channel: string, markdown: string) => ({
  boardId,
  idempotencyKey: randomUUID(),
  action: { case: 'post' as const, value: { channel, content: { markdown } } },
});

resolveHosted(stack);

beforeAll(async () => {
  boardId = `brd_${newUlid()}`;
  const { board: client } = await throughConsole(stack, owner);
  await client.mutateBoard({ boardId, action: { case: 'createName', value: 'Acceptance' } });
  for (const channel of ['shared', 'private']) {
    await client.mutateBoard({ boardId, action: { case: 'createChannel', value: channel } });
  }
  // A grant on a channel replaces the wider ones there, so the owner needs one beside the member's.
  for (const [id, person, permissions] of [
    [ownerGrant, owner, everything],
    [memberGrant, member, [READ, POST]],
  ] as const) {
    const grantee = { target: { case: 'person' as const, value: person.principal } };
    await client.mutateBoard({
      boardId,
      action: { case: 'grant', value: { id, pattern: 'shared', grantee, permissions: [...permissions] } },
    });
  }
});

describe('one person through both Console gateways', () => {
  const signIn = (person: Person) => Promise.all(gateways.map((gateway) => gateway.signIn(stack, person)));

  // Everything Board says about who this is and what they may do.
  async function report({ identity, board: client }: SignIn) {
    const access = async (channel: string) => {
      const decision = await outcome(client.explainAccess({ boardId, channel }));
      if (typeof decision === 'string') return decision;
      return { grants: decision.decidingGrantIds, permissions: [...decision.permissions].sort() };
    };
    const view = await client.getBoard({ boardId, includeActivity: true });
    const { boards } = await client.listBoards({});
    return {
      ...identity,
      principal: view.viewerActor,
      channels: [...view.channels].sort(),
      boards: boards.map(({ id }) => id),
      shared: await access('shared'),
      private: await access('private'),
    };
  }

  it('is the same issuer, subject, tenant and access for a member', async () => {
    const reports = await Promise.all((await signIn(member)).map(report));
    for (const seen of reports) {
      expect(seen).toEqual({
        issuer: stack.issuer,
        subject: member.subject,
        principal: member.principal,
        channels: ['shared'],
        boards: [boardId],
        shared: { grants: [memberGrant], permissions: [READ, POST] },
        private: { grants: [], permissions: [] },
      });
    }
  });

  it('is the same issuer, subject, tenant and access for an administrator', async () => {
    const reports = await Promise.all((await signIn(owner)).map(report));
    for (const seen of reports) {
      expect(seen).toMatchObject({
        issuer: stack.issuer,
        subject: owner.subject,
        principal: owner.principal,
        channels: ['private', 'shared'],
        shared: { grants: [ownerGrant], permissions: everything },
        private: { permissions: everything },
      });
      expect(seen).toEqual(reports[0]);
    }
  });

  it('writes as the same author, and only where the grant allows it', async () => {
    const [reader] = await signIn(owner);
    for (const { board: client } of await signIn(member)) {
      const { threadId } = await client.writeMessage(post('shared', 'Written through one gateway.'));
      const thread = await reader.board.getThread({ boardId, threadId });
      expect(thread.messages.map(({ author }) => author)).toEqual([member.principal]);
      expect(await outcome(client.writeMessage(post('private', 'Not allowed.')))).toBe('PermissionDenied');
    }
  });

  // The administrator relation names the id this same issuer and subject would have in another tenant. A gateway that
  // took the tenant from anywhere but its own configuration could let them in.
  it('is nobody when their access belongs to another tenant', async () => {
    for (const { identity, board: client } of await signIn(visitor)) {
      expect(identity).toEqual({ issuer: stack.issuer, subject: visitor.subject });
      expect(await outcome(client.getBoard({ boardId }))).toBe('PermissionDenied');
      expect(await outcome(client.writeMessage(post('shared', 'Not allowed.')))).toBe('PermissionDenied');
    }
  });

  it.each(gateways)('refuses a page that shows a replaced session through $name', async ({ signIn }) => {
    const browser = signIn === throughConsole ? new Browser(stack.console) : undefined;
    const replaced = await signIn(stack, member, browser);
    expect((await replaced.naming(replaced.tag)).status).toBe(200);
    const current = await signIn(stack, member, browser);
    expect(current.tag).not.toBe(replaced.tag);

    const refused = await current.naming(replaced.tag);
    expect(refused.status).toBe(409);
    expect(refused.headers.get('TrogonAI-Session')).toBe('mismatch');
    expect((await current.naming(current.tag)).status).toBe(200);
  });
});

describe('an API token at the Console that also signs browsers in', () => {
  it('reads and writes as the person it names, with no session', async () => {
    const client = withApiToken(stack, stack.apiTokens.member);
    const view = await client.getBoard({ boardId, includeActivity: true });
    expect(view.viewerActor).toBe(member.principal);
    expect(view.channels).toEqual(['shared']);
    const { threadId } = await client.writeMessage(post('shared', 'Written with an API token.'));
    const thread = await client.getThread({ boardId, threadId });
    expect(thread.messages.map(({ author }) => author)).toEqual([member.principal]);
    expect(await outcome(client.writeMessage(post('private', 'Not allowed.')))).toBe('PermissionDenied');
  });

  it('decides alone when the owner is signed in beside it, even when it is refused', async () => {
    const browser = new Browser(stack.hosted);
    const session = await throughConsole(stack, owner, browser);
    const accepted = withApiToken(stack, stack.apiTokens.member, browser);
    expect((await accepted.getBoard({ boardId, includeActivity: true })).viewerActor).toBe(member.principal);
    const refused = withApiToken(stack, stack.apiTokens.misaddressed, browser);
    expect(await outcome(refused.getBoard({ boardId, includeActivity: true }))).toBe('Unauthenticated');
    expect((await session.board.getBoard({ boardId, includeActivity: true })).viewerActor).toBe(owner.principal);
  });
});

describe('the sandbox terminal through direct sign-in', () => {
  let agent: AgentSandbox;
  let shell: { leaseId: string; terminalId: string };
  let threadId: string;
  let held: HeldRun;

  beforeAll(async () => {
    agent = await AgentSandbox.connect(stack);
    shell = await agent.startShell(stack.sandbox.agent);

    const { board: client } = await throughConsole(stack, owner);
    const change = (action: Parameters<typeof client.changeTask>[0]['action'], taskId = '') =>
      client.changeTask({ boardId, taskId, idempotencyKey: randomUUID(), action });
    const created = await change({
      case: 'create',
      value: { post: { channel: 'shared', content: { markdown: 'Work in a sandbox.' } } },
    });
    threadId = created.threadId;
    const { lease } = await change({ case: 'claim', value: { leaseMs: 600_000n } }, created.taskId);
    const run = { epoch: lease!.epoch, session: 'acceptance' };
    const liveRun = {
      machine: 'acceptance',
      agent: 'acceptance',
      terminal: `sandbox-terminal:${shell.leaseId}:${shell.terminalId}`,
    };
    await change({ case: 'recordSession', value: run }, created.taskId);
    await change(
      { case: 'recordLiveRun', value: { ...run, liveRun: { ...liveRun, liveness: 'running' } } },
      created.taskId,
    );
    held = {
      ...liveRun,
      epoch: Number(run.epoch),
      holder: lease!.holder,
      session: run.session,
      instance: 'worker-1',
    };
  });

  beforeEach(() => setWorker(stack, held));

  afterAll(async () => {
    if (shell) await agent.call('sandbox_delete_lease', { lease_id: shell.leaseId });
    agent?.close();
  });

  // The page's own terminal session, on a socket this suite can also write to behind its back.
  async function open(browser: Browser, { board: client, liveRun, tag }: SignIn) {
    const url = terminalSocketUrl(tag, { origin: stack.console });
    const sockets: WebSocket[] = [];
    const page = new TerminalSession({
      sessionTag: tag,
      readThread: (thread, signal) => client.getThread({ boardId, threadId: thread }, { signal }),
      probeRun: (thread, signal) => liveRun(boardId, thread, signal),
      createSocket: () => {
        const socket = consoleSocket(browser, url);
        sockets.push(socket);
        return socket;
      },
    });
    page.update(terminalBinding(boardId, await client.getThread({ boardId, threadId })));
    return { page, sockets, url };
  }

  const reaches = (page: TerminalSession, state: Partial<TerminalState>) =>
    vi.waitFor(() => expect(page.getSnapshot()).toMatchObject(state), 15_000);

  async function attach(browser: Browser, signIn: SignIn) {
    const { page, sockets, url } = await open(browser, signIn);
    await reaches(page, { worker: 'alive' });
    await page.attach(false);
    await reaches(page, { phase: 'writing' });
    return { page, socket: sockets[0], url };
  }

  // The output is not in the line that asks for it, so an echo of the input can never pass for the shell's answer.
  const say = (word: string) => `printf '%s:%s:end\\n' ${word} "$state"`;
  const sees = (page: TerminalSession, text: string) =>
    vi.waitFor(() => expect(page.getSnapshot().log).toContain(text), 15_000);

  it('exchanges input and output, and ends with the session that opened it', async () => {
    const nonce = randomUUID();
    const browser = new Browser(stack.console);
    const first = await throughConsole(stack, owner, browser);
    const cookie = browser.cookie;
    const terminal = await attach(browser, first);
    await terminal.page.send(`state=${nonce}; ${say('first')}`);
    await sees(terminal.page, `first:${nonce}:end`);
    await terminal.page.send(say('second'));
    await sees(terminal.page, `second:${nonce}:end`);

    // Another tab signs in, which replaces the session this terminal was opened with.
    const second = await throughConsole(stack, owner, browser);
    expect(await upgradeStatus(terminal.url, stack.console, browser.cookie)).toBe(409);
    expect(await upgradeStatus(terminal.url, stack.console, cookie)).toBe(401);

    // Written past the page, which would refuse to send it or hang up on the answer: the Console server has to do both.
    terminal.socket.onmessage = null;
    const data = Buffer.from(`${say('late')}\n`).toString('base64');
    const payload = { terminal_id: shell.terminalId, data };
    terminal.socket.send(JSON.stringify({ kind: 'request', id: 'late', tool: 'sandbox_terminal_input', payload }));
    await vi.waitFor(() => expect(terminal.socket.readyState).toBe(WebSocket.CLOSED), 15_000);

    // The shell outlives the socket. The session that replaced it takes over and finds nothing typed in between.
    const taken = await attach(browser, second);
    await taken.page.send(say('third'));
    await sees(taken.page, `third:${nonce}:end`);
    expect(taken.page.getSnapshot().log).toContain(`second:${nonce}:end`);
    expect(taken.page.getSnapshot().log).not.toContain('late');
    taken.page.dispose();
  });

  // The task keeps its lease and its recorded live run throughout, which is all a crashed worker leaves behind.
  it('is offered only while the worker answers Board, and never reaches the shell of a dead one', async () => {
    await setWorker(stack, null);
    const browser = new Browser(stack.console);
    const signIn = await throughConsole(stack, owner, browser);
    expect(await signIn.liveRun(boardId, threadId)).toEqual({ verified: false, reason: 'unavailable' });
    const { page, sockets } = await open(browser, signIn);
    await reaches(page, { phase: 'idle', worker: 'unavailable' });
    await page.attach(false);
    expect(page.getSnapshot()).toMatchObject({ phase: 'idle', worker: 'unavailable' });
    expect(sockets).toHaveLength(0);

    await setWorker(stack, held);
    await page.attach(false);
    await reaches(page, { phase: 'writing', worker: 'alive' });

    await setWorker(stack, null);
    await page.send(say('orphaned'));
    expect(page.getSnapshot()).toMatchObject({ phase: 'idle', worker: 'unavailable', log: '' });
    page.dispose();

    // The shell is still there, and never got the line written after its worker died.
    await setWorker(stack, held);
    const later = await attach(browser, signIn);
    await later.page.send(say('later'));
    await sees(later.page, 'later:');
    expect(later.page.getSnapshot().log).not.toContain('orphaned');
    later.page.dispose();
  });

  it('gives a page without a session no terminal', async () => {
    const url = terminalSocketUrl(undefined, { origin: stack.console });
    expect(await upgradeStatus(url, stack.console, '')).toBe(401);
  });
});
