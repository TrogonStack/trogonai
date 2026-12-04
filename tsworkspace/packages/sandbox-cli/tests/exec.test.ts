import { mkdtemp, readFile, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { PassThrough } from 'node:stream';

import type { WsFrame } from '@trogonai/sandbox-ws-client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { runCli } from '../src/cli.js';
import { baseArgv, onRequest, sendResult, startFakeGateway, stopFakeGateway, type FakeGateway } from './harness.js';

describe('sandbox exec', () => {
  let gateway: FakeGateway;
  let stdoutSpy: ReturnType<typeof vi.spyOn>;
  let stderrSpy: ReturnType<typeof vi.spyOn>;

  beforeEach(async () => {
    gateway = await startFakeGateway();
    stdoutSpy = vi.spyOn(process.stdout, 'write').mockImplementation(() => true);
    stderrSpy = vi.spyOn(process.stderr, 'write').mockImplementation(() => true);
  });

  afterEach(async () => {
    stdoutSpy.mockRestore();
    stderrSpy.mockRestore();
    await stopFakeGateway(gateway);
  });

  it('propagates a zero exit code and prints stdout on success', async () => {
    let received: Extract<WsFrame, { kind: 'request' }> | undefined;
    onRequest(gateway, 'sandbox_run_command', (frame, socket) => {
      received = frame;
      sendResult(socket, frame.id, {
        outcome: 'completed',
        exit_code: 0,
        stdout: Array.from(Buffer.from('hello\n')),
        stderr: [],
      });
    });

    const exitCode = await runCli(baseArgv(gateway, ['exec', 'lease-1', '--', 'echo', 'hi']));

    expect(exitCode).toBe(0);
    const payload = received?.payload as { command: string[]; lease_id: string };
    expect(payload.command).toEqual(['echo', 'hi']);
    expect(payload.lease_id).toBe('lease-1');
    const printed = stdoutSpy.mock.calls.map((call: unknown[]) => call[0]).join('');
    expect(printed).toContain('hello');
  });

  it('writes a completion receipt for a guest exit without changing its exit code', async () => {
    onRequest(gateway, 'sandbox_run_command', (frame, socket) =>
      sendResult(socket, frame.id, { outcome: 'completed', exit_code: 9, stdout: [], stderr: [] }),
    );
    const directory = await mkdtemp(join(tmpdir(), 'sandbox-cli-exit-'));
    try {
      const receipt = join(directory, 'exit.json');
      expect(
        await runCli(baseArgv(gateway, ['exec', 'lease-1', '--stdio', '--exit-receipt', receipt, '--', '/guest/tool'])),
      ).toBe(9);
      expect(JSON.parse(await readFile(receipt, 'utf8'))).toEqual({ exit_code: 9 });
    } finally {
      await rm(directory, { recursive: true, force: true });
    }
  });

  it('propagates a nonzero exit code and prints stderr', async () => {
    onRequest(gateway, 'sandbox_run_command', (frame, socket) => {
      sendResult(socket, frame.id, {
        outcome: 'completed',
        exit_code: 7,
        stdout: [],
        stderr: Array.from(Buffer.from('boom\n')),
      });
    });

    const exitCode = await runCli(baseArgv(gateway, ['exec', 'lease-1', '--', 'false']));

    expect(exitCode).toBe(7);
    const printedErr = stderrSpy.mock.calls.map((call: unknown[]) => call[0]).join('');
    expect(printedErr).toContain('boom');
  });

  it('errors clearly when no remote command is given after --', async () => {
    const exitCode = await runCli(baseArgv(gateway, ['exec', 'lease-1']));
    expect(exitCode).toBe(1);
    const printedErr = stderrSpy.mock.calls.map((call: unknown[]) => call[0]).join('');
    expect(printedErr).toContain('missing remote command');
  });

  it('prints the execution id and exits 0 when --detached is set', async () => {
    onRequest(gateway, 'sandbox_run_command', (frame, socket) => {
      sendResult(socket, frame.id, { outcome: 'started', execution_id: 'exec-123' });
    });

    const exitCode = await runCli(baseArgv(gateway, ['exec', 'lease-1', '--detached', '--', 'sleep', '10']));

    expect(exitCode).toBe(0);
    const printed = stdoutSpy.mock.calls.map((call: unknown[]) => call[0]).join('');
    expect(printed).toContain('exec-123');
  });

  it('bridges binary input and EOF, drains both output pipes, and preserves the guest exit status', async () => {
    const input = new PassThrough();
    const stdinSpy = vi.spyOn(process, 'stdin', 'get').mockReturnValue(input as unknown as typeof process.stdin);
    const localInput = [0, 128, 255, 10];
    const stdout: number[] = [];
    const stderr: number[] = [];
    const received: unknown[] = [];
    let eof = false;

    stdoutSpy.mockImplementation((chunk: Uint8Array, callback: () => void) => {
      stdout.push(...chunk);
      if (stdout.length === 1) input.end(Buffer.from(localInput));
      callback();
      return true;
    });
    stderrSpy.mockImplementation((chunk: Uint8Array, callback: () => void) => {
      stderr.push(...chunk);
      callback();
      return true;
    });
    onRequest(gateway, 'sandbox_run_command', (frame, socket) => {
      expect(frame.payload).toMatchObject({
        lease_id: 'lease-1',
        command: ['/guest/tool', '--arg'],
        detached: true,
        stream_output: true,
        output_retention: 'stream_only',
        stdin: 'interactive',
        env: { ONLY_EXPLICIT: 'yes' },
        timeout_seconds: 15,
      });
      expect((frame.payload as { env: unknown }).env).toEqual({ ONLY_EXPLICIT: 'yes' });
      sendResult(socket, frame.id, { outcome: 'started', execution_id: 'exec-stdio' });
    });
    onRequest(gateway, 'sandbox_write_stdin', (frame, socket) => {
      const payload = frame.payload as { seq: number; eof: boolean };
      received.push(payload);
      eof ||= payload.eof;
      sendResult(socket, frame.id, { outcome: 'written', next_seq: payload.seq + 1 });
    });
    onRequest(gateway, 'sandbox_read_logs', (frame, socket) => {
      const { after_seq } = frame.payload as { after_seq: number };
      if (after_seq === 0) {
        sendResult(socket, frame.id, {
          outcome: 'logs',
          chunks: [{ log_seq: 4, seq: 0, stream: 'stdout', data: [0] }],
          next_seq: 4,
          has_more: false,
          truncated: false,
          exited: false,
        });
      } else if (eof) {
        sendResult(socket, frame.id, {
          outcome: 'logs',
          chunks: [
            { log_seq: 9, seq: 0, stream: 'stderr', data: [255, 0] },
            { log_seq: 16, seq: 1, stream: 'stdout', data: [128, 10] },
          ],
          next_seq: 16,
          has_more: false,
          truncated: false,
          exited: true,
        });
      } else {
        sendResult(socket, frame.id, {
          outcome: 'logs',
          chunks: [],
          next_seq: after_seq,
          has_more: false,
          truncated: false,
          exited: false,
        });
      }
    });
    onRequest(gateway, 'sandbox_poll_command', (frame, socket) => {
      sendResult(
        socket,
        frame.id,
        eof ? { outcome: 'completed', exit_code: 17, stdout: [], stderr: [] } : { outcome: 'running' },
      );
    });

    try {
      const code = await runCli(
        baseArgv(gateway, [
          'exec',
          'lease-1',
          '--stdio',
          '--timeout',
          '15',
          '--env',
          'ONLY_EXPLICIT=yes',
          '--',
          '/guest/tool',
          '--arg',
        ]),
      );
      expect(code).toBe(17);
      expect(stdout).toEqual([0, 128, 10]);
      expect(stderr).toEqual([255, 0]);
      expect(received).toEqual([
        expect.objectContaining({ execution_id: 'exec-stdio', seq: 0, data: localInput, eof: false }),
        expect.objectContaining({ execution_id: 'exec-stdio', seq: 1, data: [], eof: true }),
      ]);
    } finally {
      stdinSpy.mockRestore();
      input.destroy();
    }
  });

  it('confirms the guest command exited before returning from an interrupt during launch', async () => {
    const control: string[] = [];
    onRequest(gateway, 'sandbox_run_command', (frame, socket) => {
      process.emit('SIGTERM');
      sendResult(socket, frame.id, { outcome: 'started', execution_id: 'exec-interrupted' });
    });
    onRequest(gateway, 'sandbox_kill_command', (frame, socket) => {
      expect(frame.payload).toMatchObject({ lease_id: 'lease-1', execution_id: 'exec-interrupted', signal: 'kill' });
      control.push('kill');
      sendResult(socket, frame.id, { outcome: 'signaled' });
    });
    onRequest(gateway, 'sandbox_poll_command', (frame, socket) => {
      expect(frame.payload).toMatchObject({ lease_id: 'lease-1', execution_id: 'exec-interrupted' });
      control.push('confirmed');
      sendResult(socket, frame.id, { outcome: 'completed', exit_code: 137, stdout: [], stderr: [] });
    });
    expect(await runCli(baseArgv(gateway, ['exec', 'lease-1', '--stdio', '--', '/guest/tool']))).toBe(143);
    expect(control).toEqual(['kill', 'confirmed']);
    expect(stdoutSpy).not.toHaveBeenCalled();
  });

  it('stops the exact guest execution when the stdout pipe fails', async () => {
    const input = new PassThrough();
    const stdinSpy = vi.spyOn(process, 'stdin', 'get').mockReturnValue(input as unknown as typeof process.stdin);
    let killed = false;
    stdoutSpy.mockImplementationOnce((_chunk: Uint8Array, callback: (error: Error) => void) => {
      callback(new Error('output pipe closed'));
      return false;
    });
    onRequest(gateway, 'sandbox_run_command', (frame, socket) => {
      sendResult(socket, frame.id, { outcome: 'started', execution_id: 'exec-broken-pipe' });
    });
    onRequest(gateway, 'sandbox_read_logs', (frame, socket) => {
      sendResult(socket, frame.id, {
        outcome: 'logs',
        chunks: [{ log_seq: 1, seq: 0, stream: 'stdout', data: [10] }],
        next_seq: 1,
        has_more: false,
        truncated: false,
        exited: false,
      });
    });
    onRequest(gateway, 'sandbox_kill_command', (frame, socket) => {
      expect(frame.payload).toMatchObject({ lease_id: 'lease-1', execution_id: 'exec-broken-pipe', signal: 'kill' });
      killed = true;
      sendResult(socket, frame.id, { outcome: 'signaled' });
    });
    onRequest(gateway, 'sandbox_poll_command', (frame, socket) => {
      sendResult(
        socket,
        frame.id,
        killed ? { outcome: 'completed', exit_code: 137, stdout: [], stderr: [] } : { outcome: 'running' },
      );
    });
    try {
      expect(await runCli(baseArgv(gateway, ['exec', 'lease-1', '--stdio', '--', '/guest/tool']))).toBe(1);
      expect(killed).toBe(true);
      expect(stderrSpy).toHaveBeenCalledWith(expect.stringContaining('output pipe closed'));
    } finally {
      stdinSpy.mockRestore();
      input.destroy();
    }
  });
});
