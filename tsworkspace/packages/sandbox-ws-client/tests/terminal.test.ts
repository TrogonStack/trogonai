import { afterEach, beforeEach, describe, expect, it } from 'vitest';

import { MemorySandboxClient, Sandbox, SandboxWsError, Terminal, leaseId, tenantId } from '../src/index.ts';
import {
  connectTestClient,
  onRequest,
  respond,
  respondError,
  send,
  startFakeServer,
  stopFakeServer,
  type RequestFrame,
  type ServerContext,
} from './harness.ts';

const b64 = (s: string) => Buffer.from(s).toString('base64');

describe('Sandbox.terminal', () => {
  let ctx: ServerContext;
  let requests: RequestFrame[];

  beforeEach(async () => {
    ctx = await startFakeServer();
    requests = [];
  });

  afterEach(async () => {
    await stopFakeServer(ctx);
  });

  function sandboxOver(client: Awaited<ReturnType<typeof connectTestClient>>): Sandbox {
    return new Sandbox(client, {
      sandboxId: leaseId('lease-1'),
      provider: 'docker' as never,
      deadline: new Date(Date.now() + 60_000),
    });
  }

  it('opens, streams output that beats the reply, forwards input and resize, and ends on exit', async () => {
    onRequest(ctx, (frame, socket) => {
      requests.push(frame);
      if (frame.tool === 'sandbox_terminal_open') {
        // The gateway is subscribed before it opens, so output can precede the reply.
        send(socket, { kind: 'event', stream_id: 't1', event: { type: 'data', seq: 0, data: b64('$ ') } });
        respond(socket, frame, { outcome: 'opened', terminal_id: 't1' });
        send(socket, { kind: 'event', stream_id: 't1', event: { type: 'data', seq: 1, data: b64('hi\r\n') } });
        send(socket, { kind: 'event', stream_id: 't1', event: { type: 'exit', seq: 2, exit_code: 3 } });
      } else {
        respond(socket, frame, { outcome: 'done' });
      }
    });
    const client = await connectTestClient(ctx);
    const term = await sandboxOver(client).terminal({ cols: 100, rows: 30 });

    await term.write('ls\n');
    await term.resize(120, 40);
    await term.close();
    await term.close();

    const text: string[] = [];
    let exit: number | undefined;
    for await (const chunk of term) {
      if (chunk.type === 'data') {
        text.push(new TextDecoder().decode(chunk.bytes));
      } else {
        exit = chunk.exitCode;
      }
    }
    expect(text.join('')).toBe('$ hi\r\n');
    expect(exit).toBe(3);

    const open = requests.find((r) => r.tool === 'sandbox_terminal_open')!;
    expect(open.payload).toEqual({ lease_id: 'lease-1', cols: 100, rows: 30 });
    const input = requests.find((r) => r.tool === 'sandbox_terminal_input')!;
    expect(input.payload).toEqual({ terminal_id: 't1', data: b64('ls\n') });
    const resize = requests.find((r) => r.tool === 'sandbox_terminal_resize')!;
    expect(resize.payload).toEqual({ terminal_id: 't1', cols: 120, rows: 40 });
    expect(requests.filter((r) => r.tool === 'sandbox_terminal_close')).toHaveLength(1);
    client.close();
  });

  it('yields a resync chunk instead of mistaking it for the end of the terminal', async () => {
    onRequest(ctx, (frame, socket) => {
      if (frame.tool === 'sandbox_terminal_open') {
        respond(socket, frame, { outcome: 'opened', terminal_id: 't1' });
        send(socket, { kind: 'event', stream_id: 't1', event: { type: 'resync', from_seq: 7 } });
        send(socket, { kind: 'event', stream_id: 't1', event: { type: 'data', seq: 7, data: b64('$ ') } });
        send(socket, { kind: 'event', stream_id: 't1', event: { type: 'exit', seq: 8 } });
      } else {
        respond(socket, frame, { outcome: 'done' });
      }
    });
    const client = await connectTestClient(ctx);
    const term = await sandboxOver(client).terminal();
    const types: string[] = [];
    let fromSeq: number | undefined;
    for await (const chunk of term) {
      types.push(chunk.type);
      if (chunk.type === 'resync') {
        fromSeq = chunk.fromSeq;
      }
    }
    expect(types).toEqual(['resync', 'data', 'exit']);
    expect(fromSeq).toBe(7);
    client.close();
  });

  it('requires an explicit persistence receipt and closes a legacy socket-bound shell', async () => {
    onRequest(ctx, (frame, socket) => {
      requests.push(frame);
      if (frame.tool === 'sandbox_terminal_open') {
        respond(socket, frame, { outcome: 'opened', terminal_id: 'legacy' });
      } else {
        respond(socket, frame, { outcome: 'done' });
      }
    });
    const client = await connectTestClient(ctx);
    await expect(sandboxOver(client).terminal({ persistent: true })).rejects.toMatchObject({ code: 'unsupported' });
    expect(requests.map((r) => r.tool)).toEqual(['sandbox_terminal_open', 'sandbox_terminal_close']);
    expect(requests[0].payload).toMatchObject({ persistent: true });
    expect(requests[1].payload).toEqual({ terminal_id: 'legacy' });
    client.close();
  });

  it('exposes persistence only after the gateway acknowledges it', async () => {
    onRequest(ctx, (frame, socket) => {
      respond(socket, frame, { outcome: 'opened', terminal_id: 't1', persistent: true });
    });
    const client = await connectTestClient(ctx);
    const terminal = await sandboxOver(client).terminal({ persistent: true });
    expect(terminal.persistent).toBe(true);
    client.close();
  });

  it('resumes after sequence zero and keeps a replacement stream safe from the old iterator', async () => {
    onRequest(ctx, (frame, socket) => {
      requests.push(frame);
      if (frame.tool === 'sandbox_terminal_detach') {
        respond(socket, frame, { outcome: 'done' });
      } else if (frame.tool === 'sandbox_terminal_attach') {
        send(socket, { kind: 'event', stream_id: 't1', event: { type: 'resync', from_seq: 5 } });
        respond(socket, frame, { outcome: 'opened', terminal_id: 't1', persistent: true });
      } else if (frame.tool === 'sandbox_terminal_input') {
        respond(socket, frame, { outcome: 'done' });
        send(socket, { kind: 'event', stream_id: 't1', event: { type: 'exit', seq: 5 } });
      } else {
        send(socket, { kind: 'event', stream_id: 't1', event: { type: 'data', seq: 0, data: b64('$ ') } });
        respond(socket, frame, { outcome: 'opened', terminal_id: 't1', persistent: true });
      }
    });
    const client = await connectTestClient(ctx);
    const sandbox = sandboxOver(client);
    const original = await sandbox.terminal({ persistent: true });
    const old = original[Symbol.asyncIterator]();
    expect((await old.next()).value).toMatchObject({ seq: 0 });
    await original.detach();
    const resumed = await sandbox.attachTerminal(original.terminalId, { resumeFrom: 0 });
    expect(requests[1].payload).toEqual({ terminal_id: 't1' });
    expect(requests[2].payload).toEqual({ lease_id: 'lease-1', terminal_id: 't1', resume_from: 0 });
    expect((await old.next()).done).toBe(true);
    await expect(original.close()).rejects.toMatchObject({ code: 'invalid_request' });
    await expect(original.write('x')).rejects.toMatchObject({ code: 'invalid_request' });
    await expect(original.resize(90, 30)).rejects.toMatchObject({ code: 'invalid_request' });
    await expect(sandbox.attachTerminal('t1')).rejects.toMatchObject({ code: 'invalid_request' });
    await resumed.write('exit');
    expect(await Array.fromAsync(resumed)).toEqual([
      { type: 'resync', fromSeq: 5 },
      { type: 'exit', seq: 5 },
    ]);
    client.close();
  });

  it('rejects unsafe offsets and frees a failed attachment for retry', async () => {
    onRequest(ctx, (frame, socket) => {
      requests.push(frame);
      respond(socket, frame, {
        outcome: 'opened',
        terminal_id: requests.length === 1 ? 'wrong' : 't1',
        persistent: true,
      });
    });
    const client = await connectTestClient(ctx);
    const sandbox = sandboxOver(client);
    for (const resumeFrom of [-1, 1.5, NaN, Number.MAX_SAFE_INTEGER + 1]) {
      await expect(sandbox.attachTerminal('t1', { resumeFrom })).rejects.toMatchObject({ code: 'invalid_request' });
    }
    await expect(sandbox.attachTerminal('t1')).rejects.toMatchObject({ code: 'invalid_response' });
    await expect(sandbox.attachTerminal('t1')).resolves.toMatchObject({ terminalId: 't1', persistent: true });
    expect(requests[1].payload).toEqual({ lease_id: 'lease-1', terminal_id: 't1' });
    client.close();
  });

  it('lets an observer read and detach while refusing changes to the terminal', async () => {
    onRequest(ctx, (frame, socket) => {
      requests.push(frame);
      if (frame.tool === 'sandbox_terminal_attach') {
        respond(socket, frame, { outcome: 'opened', terminal_id: 't1', persistent: true, read_only: true });
        send(socket, { kind: 'event', stream_id: 't1', event: { type: 'data', seq: 0, data: b64('$ ') } });
      } else {
        respond(socket, frame, { outcome: 'done' });
      }
    });
    const client = await connectTestClient(ctx);
    const viewer = await sandboxOver(client).attachTerminal('t1', { readOnly: true });
    expect(viewer.readOnly).toBe(true);
    const events = viewer[Symbol.asyncIterator]();
    expect((await events.next()).value).toMatchObject({ type: 'data', seq: 0 });
    await expect(viewer.write('exit')).rejects.toThrow('read-only');
    await expect(viewer.resize(90, 30)).rejects.toThrow('read-only');
    await expect(viewer.close()).rejects.toThrow('read-only');
    await viewer.detach();
    expect((await events.next()).done).toBe(true);
    expect(requests.map((r) => r.tool)).toEqual(['sandbox_terminal_attach', 'sandbox_terminal_detach']);
    expect(requests[0].payload).toEqual({ lease_id: 'lease-1', terminal_id: 't1', read_only: true });
    client.close();
  });

  it('releases an unexpected writer slot if a gateway ignores read_only', async () => {
    onRequest(ctx, (frame, socket) => {
      requests.push(frame);
      if (frame.tool === 'sandbox_terminal_attach') {
        respond(socket, frame, { outcome: 'opened', terminal_id: 't1', persistent: true });
      } else {
        respond(socket, frame, { outcome: 'done' });
      }
    });
    const client = await connectTestClient(ctx);
    await expect(sandboxOver(client).attachTerminal('t1', { readOnly: true })).rejects.toMatchObject({
      code: 'unsupported',
    });
    expect(requests.map((r) => r.tool)).toEqual(['sandbox_terminal_attach', 'sandbox_terminal_detach']);
    client.close();
  });

  it('surfaces an unsupported provider as a typed error', async () => {
    onRequest(ctx, (frame, socket) => {
      respondError(socket, frame, 'unsupported', 'the provider does not support interactive terminals');
    });
    const client = await connectTestClient(ctx);
    await expect(sandboxOver(client).terminal()).rejects.toBeInstanceOf(SandboxWsError);
    client.close();
  });

  it('the in-memory client refuses terminals instead of faking one', async () => {
    const client = new MemorySandboxClient();
    const sandbox = await Sandbox.create(client, { tenant: tenantId('acme'), timeoutMs: 60_000 });
    await expect(sandbox.terminal()).rejects.toBeInstanceOf(SandboxWsError);
  });
});

describe('Terminal.close', () => {
  it('coalesces an in-flight close, retries rejection, and memoizes success', async () => {
    const client = new MemorySandboxClient();
    let calls = 0;
    const firstAttempt = Promise.withResolvers<void>();
    client.terminalClose = () => {
      calls += 1;
      return calls === 1 ? firstAttempt.promise : Promise.resolve();
    };
    const events = { async *[Symbol.asyncIterator]() {} };
    const terminal = new Terminal(client, 'owned-terminal', events);
    const first = terminal.close();
    expect(terminal.close()).toBe(first);
    const refusal = new Error('terminal output did not finish before the close deadline');
    firstAttempt.reject(refusal);
    await expect(first).rejects.toBe(refusal);
    const retry = terminal.close();
    expect(calls).toBe(2);
    await retry;
    expect(terminal.close()).toBe(retry);
    expect(calls).toBe(2);
  });
});
