import type { Writable } from 'node:stream';
import { pipeline } from 'node:stream/promises';

import {
  Command as SandboxCommand,
  SandboxWsError,
  StdinError,
  TransportError,
  type LeaseId,
  type SandboxWsClient,
} from '@trogonai/sandbox-ws-client';

const DEFAULT_TIMEOUT_SECONDS = 3_600;
const MAX_TIMEOUT_SECONDS = 86_400;
const START_TIMEOUT_MS = 40_000;
const CLEANUP_TIMEOUT_MS = 10_000;
const OUTPUT_SETTLE_MS = 10_000;
const LOG_WAIT_MS = 250;

type Connect = () => Promise<{ client: SandboxWsClient }>;

interface StdioOptions {
  cwd?: string;
  env?: Record<string, string>;
  runAsUser?: string;
  timeoutSeconds: number;
  onCompleted?: (exitCode: number) => Promise<void>;
}

class Interrupted extends Error {
  constructor(readonly status: number) {
    super('stdio interrupted');
  }
}

export function stdioTimeout(value: string | undefined): number {
  const seconds = value === undefined ? DEFAULT_TIMEOUT_SECONDS : Number(value);
  if (!Number.isInteger(seconds) || seconds < 1 || seconds > MAX_TIMEOUT_SECONDS) {
    throw new Error(`--stdio requires a timeout from 1 to ${MAX_TIMEOUT_SECONDS} seconds`);
  }
  return seconds;
}

export async function execStdio(
  connect: Connect,
  lease: LeaseId,
  argv: string[],
  options: StdioOptions,
): Promise<number> {
  const { client } = await connect();
  const bridge = new AbortController();
  const input = new AbortController();
  const stopInt = () => bridge.abort(new Interrupted(130));
  const stopTerm = () => bridge.abort(new Interrupted(143));
  const stopHup = () => bridge.abort(new Interrupted(129));
  const fail = (error: unknown) => bridge.abort(error);
  process.on('SIGINT', stopInt);
  process.on('SIGTERM', stopTerm);
  process.on('SIGHUP', stopHup);
  process.stdout.on('error', fail);
  process.stderr.on('error', fail);

  let command: SandboxCommand | undefined;
  let exitedAt: number | undefined;
  const interrupted = new Promise<never>((_, reject) => {
    bridge.signal.addEventListener('abort', () => reject(bridge.signal.reason), { once: true });
  });
  void interrupted.catch(() => undefined);

  try {
    // An interrupt during dispatch must still collect the execution ID, if the gateway can return it.
    const response = await startStdio(client, lease, argv, options);
    if (response.outcome === 'completed') {
      exitedAt = Date.now();
      await Promise.race([
        interrupted,
        writeOutput(process.stdout, response.stdout).then(() => writeOutput(process.stderr, response.stderr)),
      ]);
      await options.onCompleted?.(response.exit_code);
      return response.exit_code;
    }

    command = new SandboxCommand(client, lease, response.execution_id, true);
    bridge.signal.throwIfAborted();
    void forwardInput(command, input.signal).catch((error: unknown) => {
      if (!input.signal.aborted && !(error instanceof StdinError && error.code === 'already_completed')) fail(error);
    });
    const completed = command.wait({ timeoutMs: options.timeoutSeconds * 1_000 + OUTPUT_SETTLE_MS }).then((result) => {
      exitedAt = Date.now();
      input.abort();
      return result;
    });
    const finished = Promise.all([completed, forwardOutput(client, command, bridge.signal, () => exitedAt)]);
    const [result] = await Promise.race([finished, interrupted]);
    await options.onCompleted?.(result.exitCode);
    return result.exitCode;
  } catch (error) {
    input.abort();
    bridge.abort(error);
    try {
      if (command !== undefined && exitedAt === undefined) await stopCommand(connect, command);
    } catch (cleanupError) {
      if (process.stderr.destroyed) return 1;
      throw cleanupError;
    }
    if (process.stderr.destroyed) return 1;
    if (error instanceof Interrupted) return error.status;
    throw error;
  } finally {
    input.abort();
    process.off('SIGINT', stopInt);
    process.off('SIGTERM', stopTerm);
    process.off('SIGHUP', stopHup);
    process.stdout.off('error', fail);
    process.stderr.off('error', fail);
    client.close();
  }
}

async function startStdio(client: SandboxWsClient, lease: LeaseId, argv: string[], options: StdioOptions) {
  const launchKey = crypto.randomUUID();
  const unconfirmed = `could not confirm launch ${launchKey} in lease ${lease}; an execution may run for up to ${options.timeoutSeconds} seconds`;
  try {
    return await bounded(
      client.runCommand(lease, argv, {
        ...options,
        detached: true,
        streamOutput: true,
        stdin: 'interactive',
        outputRetention: 'stream_only',
        launchKey,
      }),
      START_TIMEOUT_MS,
      unconfirmed,
    );
  } catch (error) {
    if (error instanceof TransportError || (error instanceof SandboxWsError && error.outcomeUnknown)) {
      throw new Error(unconfirmed, { cause: error });
    }
    throw error;
  }
}

async function forwardInput(command: SandboxCommand, signal: AbortSignal): Promise<void> {
  await pipeline(
    process.stdin,
    async (source) => {
      for await (const chunk of source) {
        signal.throwIfAborted();
        if (!(chunk instanceof Uint8Array)) throw new Error('stdin must be a byte stream');
        await command.writeStdin(chunk);
      }
      signal.throwIfAborted();
      await command.closeStdin();
    },
    { signal },
  );
}

async function forwardOutput(
  client: SandboxWsClient,
  command: SandboxCommand,
  signal: AbortSignal,
  exited: () => number | undefined,
): Promise<void> {
  let afterSeq = 0;
  const nextChunk = { stdout: 0, stderr: 0 };
  for (;;) {
    signal.throwIfAborted();
    const page = await client.readLogs(command.sandboxId, command.cmdId, { afterSeq, waitMs: LOG_WAIT_MS });
    signal.throwIfAborted();
    if (page.outcome !== 'logs') throw new Error('--stdio requires durable command logs');
    if (page.truncated && afterSeq === 0) throw new Error('sandbox output was truncated before it could be read');
    for (const chunk of page.chunks) {
      signal.throwIfAborted();
      if (chunk.seq !== nextChunk[chunk.stream]++) throw new Error(`sandbox ${chunk.stream} output has a gap`);
      await writeOutput(process[chunk.stream], chunk.data);
    }
    if (page.exited && !page.has_more) return;
    const exitedAt = exited();
    if (page.chunks.length === 0 && exitedAt !== undefined && Date.now() - exitedAt >= OUTPUT_SETTLE_MS) {
      throw new Error(`sandbox output did not finish for execution ${command.cmdId}`);
    }
    afterSeq = page.next_seq;
  }
}

async function writeOutput(stream: Writable, bytes: number[]): Promise<void> {
  if (bytes.length === 0) return;
  await new Promise<void>((resolve, reject) => {
    stream.write(Buffer.from(bytes), (error) => (error ? reject(error) : resolve()));
  });
}

async function stopCommand(connect: Connect, command: SandboxCommand): Promise<void> {
  const unconfirmed = `could not confirm cleanup of execution ${command.cmdId} in lease ${command.sandboxId}`;
  const killAndConfirm = async (active: SandboxCommand) => {
    await active.kill('kill');
    await active.wait({ timeoutMs: CLEANUP_TIMEOUT_MS });
  };
  const started = Date.now();
  const cleanup = async () => {
    try {
      await killAndConfirm(command);
    } catch (error) {
      if (!(error instanceof TransportError) || Date.now() - started >= CLEANUP_TIMEOUT_MS) throw error;
      const { client } = await connect();
      try {
        if (Date.now() - started >= CLEANUP_TIMEOUT_MS) throw error;
        await killAndConfirm(new SandboxCommand(client, command.sandboxId, command.cmdId));
      } finally {
        client.close();
      }
    }
  };
  try {
    await bounded(cleanup(), CLEANUP_TIMEOUT_MS, unconfirmed);
  } catch (error) {
    throw new Error(unconfirmed, { cause: error });
  }
}

async function bounded<T>(operation: Promise<T>, timeoutMs: number, message: string): Promise<T> {
  let timer: ReturnType<typeof setTimeout> | undefined;
  try {
    return await Promise.race([
      operation,
      new Promise<never>((_, reject) => {
        timer = setTimeout(() => reject(new Error(message)), timeoutMs);
      }),
    ]);
  } finally {
    clearTimeout(timer);
  }
}
