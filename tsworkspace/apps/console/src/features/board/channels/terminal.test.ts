import { create, type MessageInitShape } from '@bufbuild/protobuf';
import { board } from '@trogonai/proto';
import { afterEach, beforeEach, describe, expect, it, vi, type Mock } from 'vitest';

import { TerminalSession, sameBinding, terminalBinding, terminalSocketUrl } from './terminal';
import { verifiedRun } from './test-support';

const future = BigInt(Date.now() + 600_000);

const claimed = (extra: MessageInitShape<typeof board.TaskSchema> = {}) =>
  create(board.ThreadSchema, {
    threadId: 't-1',
    task: {
      state: 'claimed',
      session: 'sess-1',
      lease: { epoch: 3n, expiresAtMs: future },
      liveRun: { liveness: 'running', terminal: 'sandbox-terminal:lease-1:term-1' },
      ...(extra as object),
    },
  });

const run = { epoch: '3', session: 'sess-1', terminal: 'sandbox-terminal:lease-1:term-1' };

class FakeSocket {
  static OPEN = 1;
  readyState = 1;
  sent: Record<string, unknown>[] = [];
  onopen?: () => void;
  onmessage?: (event: { data: string }) => void;
  onclose?: () => void;
  send(data: string) {
    this.sent.push(JSON.parse(data));
  }
  close() {
    this.readyState = 3;
  }
  reply(frame: unknown) {
    this.onmessage?.({ data: JSON.stringify(frame) });
  }
}

const opened = (readOnly: boolean) => ({
  kind: 'response',
  id: 'attach',
  result: { outcome: 'opened', terminal_id: 'term-1', persistent: true, read_only: readOnly },
});
const data = (seq: number, text: string) => ({
  kind: 'event',
  stream_id: 'term-1',
  event: { type: 'data', seq, data: btoa(text) },
});

describe('terminalBinding', () => {
  it('binds a live claimed task with a running terminal', () => {
    expect(terminalBinding('b', claimed())).toEqual({
      boardId: 'b',
      threadId: 't-1',
      epoch: '3',
      session: 'sess-1',
      leaseId: 'lease-1',
      terminalId: 'term-1',
    });
  });

  it.each([
    ['not claimed', claimed({ state: 'ready' })],
    ['expired lease', claimed({ lease: { epoch: 3n, expiresAtMs: 1n } as board.Task['lease'] })],
    ['no session', claimed({ session: '' })],
    [
      'not running',
      claimed({ liveRun: { liveness: 'stale', terminal: 'sandbox-terminal:l:t' } as board.Task['liveRun'] }),
    ],
    ['bad terminal ref', claimed({ liveRun: { liveness: 'running', terminal: 'other' } as board.Task['liveRun'] })],
  ])('refuses %s', (_name, thread) => {
    expect(terminalBinding('b', thread)).toBeUndefined();
  });

  it('refuses a missing thread and compares bindings by value', () => {
    expect(terminalBinding('b', undefined)).toBeUndefined();
    expect(sameBinding(terminalBinding('b', claimed()), terminalBinding('b', claimed()))).toBe(true);
    expect(sameBinding(terminalBinding('b', claimed()), undefined)).toBe(false);
  });
});

describe('terminalSocketUrl', () => {
  it('uses the same origin with the matching scheme', () => {
    expect(terminalSocketUrl(undefined, { origin: 'https://console.example' })).toBe('wss://console.example/v1/ws');
    expect(terminalSocketUrl(undefined, { origin: 'http://localhost:5173' })).toBe('ws://localhost:5173/v1/ws');
  });

  it('names the session the tab shows, so the Console server can refuse a replaced one', () => {
    expect(terminalSocketUrl('tag_1', { origin: 'https://console.example' })).toBe(
      'wss://console.example/v1/ws?session=tag_1',
    );
  });

  it('refuses plain http off loopback', () => {
    expect(() => terminalSocketUrl(undefined, { origin: 'http://console.example' })).toThrow('secure connection');
  });
});

describe('TerminalSession', () => {
  let socket: FakeSocket;
  let readThread: Mock<(id: string, signal: AbortSignal) => Promise<board.Thread>>;
  let probeRun: Mock<(id: string, signal: AbortSignal) => Promise<unknown>>;
  let session: TerminalSession;

  beforeEach(async () => {
    vi.stubGlobal('WebSocket', FakeSocket);
    socket = new FakeSocket();
    readThread = vi.fn(async (_id: string, _signal: AbortSignal) => claimed());
    probeRun = vi.fn(async (_id: string, _signal: AbortSignal) => verifiedRun(run));
    session = new TerminalSession({ readThread, probeRun, createSocket: () => socket as unknown as WebSocket });
    session.update(terminalBinding('b', claimed()));
    await vi.waitFor(() => expect(session.getSnapshot().worker).toBe('alive'));
  });
  afterEach(() => {
    session.dispose();
    vi.useRealTimers();
    vi.unstubAllGlobals();
  });

  const attach = async (readOnly: boolean) => {
    await session.attach(readOnly);
    socket.onopen?.();
  };

  it('verifies the thread, attaches read only and streams output', async () => {
    await attach(true);
    expect(readThread).toHaveBeenCalledWith('t-1', expect.any(AbortSignal));
    expect(socket.sent[0]).toMatchObject({
      kind: 'request',
      id: 'attach',
      tool: 'sandbox_terminal_attach',
      payload: { lease_id: 'lease-1', terminal_id: 'term-1', read_only: true },
    });
    socket.reply(opened(true));
    expect(session.getSnapshot()).toMatchObject({ phase: 'viewing', status: 'Viewing only.' });
    socket.reply(data(0, 'hello '));
    socket.reply(data(1, 'world'));
    socket.reply(data(1, 'dup'));
    expect(session.getSnapshot().log).toBe('hello world');
    expect(session.getSnapshot().gap).toBe(false);
  });

  it('resumes the last displayed sequence after detach and clears output when the binding disappears', async () => {
    await attach(true);
    socket.reply(opened(true));
    socket.reply(data(2, 'first'));
    session.detach();
    expect(socket.sent.at(-1)?.tool).toBe('sandbox_terminal_detach');
    socket = new FakeSocket();
    await attach(false);
    expect(socket.sent[0]).toMatchObject({
      tool: 'sandbox_terminal_attach',
      payload: { read_only: false, resume_from: 2 },
    });
    socket.reply(opened(false));
    socket.reply(data(3, ' second'));
    expect(session.getSnapshot().log).toBe('first second');
    session.update(undefined);
    expect(session.getSnapshot().log).toBe('');
    expect(socket.sent.map((request) => request.tool)).not.toContain('sandbox_terminal_close');
  });

  it('rejects an attach that does not match', async () => {
    await attach(true);
    socket.reply({
      kind: 'response',
      id: 'attach',
      result: { outcome: 'opened', terminal_id: 'other', persistent: true },
    });
    expect(session.getSnapshot()).toMatchObject({ phase: 'idle', status: expect.stringContaining('Cannot attach') });
  });

  it('sends a line as base64 after verifying again and confirms it', async () => {
    await attach(false);
    socket.reply(opened(false));
    expect(session.getSnapshot().phase).toBe('writing');
    await session.send('ls');
    expect(readThread).toHaveBeenCalledTimes(2);
    const input = socket.sent.at(-1)!;
    expect(input).toMatchObject({ id: 'input', tool: 'sandbox_terminal_input', payload: { terminal_id: 'term-1' } });
    expect(atob((input.payload as { data: string }).data)).toBe('ls\n');
    expect(session.getSnapshot().sending).toBe(true);
    socket.reply({ kind: 'response', id: 'input', result: { outcome: 'done' } });
    expect(session.getSnapshot().sending).toBe(false);
  });

  it('does not send in a read only view', async () => {
    await attach(true);
    socket.reply(opened(true));
    await session.send('ls');
    expect(socket.sent).toHaveLength(1);
  });

  it('stops when input is not confirmed', async () => {
    await attach(false);
    socket.reply(opened(false));
    await session.send('ls');
    socket.reply({ kind: 'response', id: 'input', result: { outcome: 'rejected' } });
    expect(session.getSnapshot()).toMatchObject({
      phase: 'idle',
      status: expect.stringContaining('Input not confirmed'),
    });
  });

  it('marks a gap on resync and on a skipped sequence, and keeps going', async () => {
    await attach(true);
    socket.reply(opened(true));
    socket.reply(data(0, 'a'));
    socket.reply(data(5, 'b'));
    expect(session.getSnapshot().gap).toBe(true);
    socket.reply({ kind: 'event', stream_id: 'term-1', event: { type: 'resync' } });
    expect(session.getSnapshot()).toMatchObject({ log: '', gap: true });
  });

  it('ends on exit with the code', async () => {
    await attach(true);
    socket.reply(opened(true));
    socket.reply({ kind: 'event', stream_id: 'term-1', event: { type: 'exit', seq: 0, exit_code: 2 } });
    expect(session.getSnapshot()).toMatchObject({ phase: 'exited', status: 'Shell exited (2).' });
  });

  it('keeps only the last 65536 characters and flags the gap', async () => {
    await attach(true);
    socket.reply(opened(true));
    socket.reply(data(0, 'x'.repeat(70000)));
    expect(session.getSnapshot().log).toHaveLength(65536);
    expect(session.getSnapshot().gap).toBe(true);
  });

  it('detaches with a detach request', async () => {
    await attach(true);
    socket.reply(opened(true));
    session.detach();
    expect(socket.sent.at(-1)).toMatchObject({ id: 'detach', tool: 'sandbox_terminal_detach' });
    expect(session.getSnapshot()).toMatchObject({ phase: 'idle', status: 'Detached. The shell can keep running.' });
  });

  it('stops when the lease moved on before attaching', async () => {
    readThread.mockResolvedValue(claimed({ lease: { epoch: 4n, expiresAtMs: future } as board.Task['lease'] }));
    await session.attach(true);
    expect(session.bound).toBe(false);
    expect(socket.sent).toHaveLength(0);
  });

  it('reports an unavailable gateway when the socket closes before attach', async () => {
    await session.attach(true);
    socket.onclose?.();
    expect(session.getSnapshot().status).toBe('Sandbox sign-in or gateway unavailable.');
  });

  it('reports a dropped connection after attach', async () => {
    await attach(true);
    socket.reply(opened(true));
    socket.onclose?.();
    expect(session.getSnapshot().status).toContain('Disconnected');
  });

  it('times out when the sandbox never answers', async () => {
    vi.useFakeTimers();
    await session.attach(true);
    await vi.advanceTimersByTimeAsync(15_001);
    expect(session.getSnapshot().status).toBe('Connection timed out.');
  });

  it('stops the session when the binding changes', async () => {
    await attach(true);
    socket.reply(opened(true));
    session.update(undefined);
    expect(session.getSnapshot().phase).toBe('idle');
    expect(session.bound).toBe(false);
  });

  it('flags invalid frames', async () => {
    await attach(true);
    socket.onmessage?.({ data: 'not json' });
    expect(session.getSnapshot().status).toBe('Invalid terminal response.');
  });

  it.each([
    ['no worker answers', { verified: false, reason: 'unavailable' }],
    ['another claim answers', verifiedRun({ ...run, epoch: '2' })],
    ['another agent session answers', verifiedRun({ ...run, session: 'sess-2' })],
    ['another terminal answers', verifiedRun({ ...run, terminal: 'sandbox-terminal:lease-1:term-2' })],
    ['the answer names no process', verifiedRun(run, '')],
    ['the answer is not one Board gives', null],
  ])('opens no socket and drops the output when %s', async (_name, answer) => {
    await attach(true);
    socket.reply(opened(true));
    socket.reply(data(0, 'secret'));
    session.detach();
    socket = new FakeSocket();
    probeRun.mockResolvedValue(answer);
    await attach(true);
    expect(probeRun).toHaveBeenLastCalledWith('t-1', expect.any(AbortSignal));
    expect(socket.sent).toHaveLength(0);
    expect(session.getSnapshot()).toMatchObject({
      phase: 'idle',
      worker: 'unavailable',
      log: '',
      status: "The task's agent process does not answer. The terminal is unavailable.",
    });
  });

  it('treats a failed check as a worker that does not answer', async () => {
    probeRun.mockRejectedValue(new Error('Board request failed (503).'));
    await session.attach(true);
    expect(session.getSnapshot()).toMatchObject({ phase: 'idle', worker: 'unavailable' });
  });

  it('never sends a line once the worker stops answering', async () => {
    await attach(false);
    socket.reply(opened(false));
    probeRun.mockResolvedValue({ verified: false, reason: 'unavailable' });
    await session.send('ls');
    expect(socket.sent.map(({ tool }) => tool)).toEqual(['sandbox_terminal_attach', 'sandbox_terminal_detach']);
    expect(session.getSnapshot()).toMatchObject({ phase: 'idle', worker: 'unavailable', sending: false });
  });

  it('ends the attachment when another process answers for the run, until it is attached again', async () => {
    await attach(false);
    socket.reply(opened(false));
    socket.reply(data(0, 'first'));
    probeRun.mockResolvedValue(verifiedRun(run, 'worker-2'));
    await session.send('ls');
    expect(socket.sent.map(({ tool }) => tool)).toEqual(['sandbox_terminal_attach', 'sandbox_terminal_detach']);
    expect(session.getSnapshot()).toMatchObject({
      phase: 'idle',
      worker: 'alive',
      log: '',
      status: "The task's agent process changed. Attach again to continue.",
    });
    socket = new FakeSocket();
    await attach(true);
    expect(socket.sent[0].payload).not.toHaveProperty('resume_from');
    socket.reply(opened(true));
    expect(session.getSnapshot().phase).toBe('viewing');
  });

  it('checks the worker again every 15 seconds, detaching when it stops and recovering when it returns', async () => {
    vi.useFakeTimers();
    session.update(undefined);
    session.update(terminalBinding('b', claimed()));
    expect(session.getSnapshot().worker).toBe('checking');
    await vi.advanceTimersByTimeAsync(0);
    await attach(true);
    socket.reply(opened(true));
    socket.reply(data(0, 'output'));
    await vi.advanceTimersByTimeAsync(15_000);
    expect(session.getSnapshot()).toMatchObject({ phase: 'viewing', worker: 'alive', log: 'output' });
    probeRun.mockResolvedValue({ verified: false, reason: 'unavailable' });
    await vi.advanceTimersByTimeAsync(15_000);
    expect(socket.sent.at(-1)?.tool).toBe('sandbox_terminal_detach');
    expect(session.getSnapshot()).toMatchObject({ phase: 'idle', worker: 'unavailable', log: '' });
    probeRun.mockResolvedValue(verifiedRun(run));
    await vi.advanceTimersByTimeAsync(15_000);
    expect(session.getSnapshot()).toMatchObject({
      phase: 'idle',
      worker: 'alive',
      status: 'Viewing does not take input control. Detach to change modes.',
    });
    session.update(undefined);
    probeRun.mockClear();
    await vi.advanceTimersByTimeAsync(60_000);
    expect(probeRun).not.toHaveBeenCalled();
  });

  it('ignores a late answer for a run it no longer shows, and checks again after one that never comes', async () => {
    vi.useFakeTimers();
    let answer!: (value: unknown) => void;
    probeRun.mockImplementationOnce(() => new Promise((resolve) => (answer = resolve)));
    session.update(undefined);
    session.update(terminalBinding('b', claimed()));
    const signal = probeRun.mock.lastCall![1];
    session.update(undefined);
    expect(signal.aborted).toBe(true);
    answer(verifiedRun(run));
    await vi.advanceTimersByTimeAsync(0);
    expect(session.getSnapshot().worker).toBe('checking');

    probeRun.mockImplementationOnce(
      (_id, stop) => new Promise((_resolve, reject) => stop.addEventListener('abort', () => reject(new Error('late')))),
    );
    session.update(terminalBinding('b', claimed()));
    await vi.advanceTimersByTimeAsync(15_000);
    expect(session.getSnapshot().worker).toBe('unavailable');
    await vi.advanceTimersByTimeAsync(15_000);
    expect(session.getSnapshot().worker).toBe('alive');
  });
});
