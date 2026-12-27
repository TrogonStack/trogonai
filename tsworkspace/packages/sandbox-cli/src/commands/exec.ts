import { writeFile } from 'node:fs/promises';

import { guestTargetSchema, providerKindSchema, leaseId, Sandbox, type UnixSignal } from '@trogonai/sandbox-ws-client';
import { Command, Option } from 'commander';

import { connectClient, requireTenant, type GlobalOptions } from '../context.js';
import {
  parseImageReference,
  parseKeyValueFlags,
  parseWasmkernelTemplate,
  requireSoleProvider,
  validateTagCount,
  virtaxLeaseOptions,
} from '../parsing.js';
import { parsePorts } from '../ports.js';
import { execStdio, stdioTimeout } from './exec-stdio.js';

interface ExecOptions extends GlobalOptions {
  cwd?: string;
  env: string[];
  user?: string;
  detached?: boolean;
  timeout?: string;
  stream?: boolean;
  stdio?: boolean;
  exitReceipt?: string;
}

/**
 * `remoteArgv` is everything after the first literal `--` on the original
 * command line, extracted by `main.ts` before commander ever sees it. This
 * keeps commander from trying to interpret the remote command's own flags
 * (e.g. `sandbox exec lease -- ls -la` should not have `-la` parsed by us).
 */
export function registerExecCommand(program: Command, remoteArgv: string[]): void {
  program
    .command('exec <lease-id>')
    .description('Run a command inside a sandbox lease (usage: sandbox exec <lease-id> -- <cmd> [args...])')
    .option('--cwd <dir>', 'working directory for the command')
    .option('--env <k=v>', 'environment variable (repeatable)', collectFlag, [])
    .option('--user <name>', 'run as this sandbox user')
    .option('--detached', 'print the execution id and return immediately, without waiting for completion')
    .option('--timeout <seconds>', 'command timeout in seconds')
    .option('--exit-receipt <file>', 'with --stdio, write a JSON receipt after the guest command exits')
    .addOption(
      new Option('--stdio', 'bridge stdin and separate live stdout and stderr').conflicts(['detached', 'stream']),
    )
    .option(
      '--stream',
      'publish incremental stdout/stderr chunks to the evidence stream as the command runs. Only has an ' +
        'observable effect combined with --detached (a non-detached exec already returns full output once it ' +
        "completes, there's nothing to stream to); with --detached, follow the live output afterward via " +
        '`sandbox logs --follow <lease-id> <execution-id>`.',
    )
    .action(async (leaseIdArg: string, opts: ExecOptions, command: Command) => {
      if (remoteArgv.length === 0) {
        throw new Error('missing remote command: usage `sandbox exec <lease-id> -- <cmd> [args...]`');
      }
      const [cmd, ...args] = remoteArgv;
      const global = command.optsWithGlobals() as GlobalOptions;
      const receipt = opts.exitReceipt;
      if (receipt !== undefined && !opts.stdio) throw new Error('--exit-receipt requires --stdio');
      if (opts.stdio) {
        const env = parseKeyValueFlags(opts.env, '--env');
        process.exitCode = await execStdio(() => connectClient(global), leaseId(leaseIdArg), [cmd, ...args], {
          cwd: opts.cwd,
          env: Object.keys(env).length > 0 ? env : undefined,
          runAsUser: opts.user,
          timeoutSeconds: stdioTimeout(opts.timeout),
          ...(receipt === undefined
            ? {}
            : {
                onCompleted: (exitCode: number) =>
                  writeFile(receipt, JSON.stringify({ exit_code: exitCode }) + '\n', { flag: 'wx', mode: 0o600 }),
              }),
        });
        return;
      }
      const { client } = await connectClient(global);
      try {
        const env = parseKeyValueFlags(opts.env, '--env');
        const response = await client.runCommand(leaseId(leaseIdArg), [cmd, ...args], {
          cwd: opts.cwd,
          env: Object.keys(env).length > 0 ? env : undefined,
          timeoutSeconds: opts.timeout !== undefined ? Number(opts.timeout) : undefined,
          detached: opts.detached,
          streamOutput: opts.stream,
          runAsUser: opts.user,
        });

        if (response.outcome === 'started') {
          process.stdout.write(`${response.execution_id}\n`);
          return;
        }

        process.stdout.write(Buffer.from(response.stdout));
        process.stderr.write(Buffer.from(response.stderr));
        process.exitCode = response.exit_code;
      } finally {
        client.close();
      }
    });
}

function collectFlag(value: string, previous: string[]): string[] {
  return [...previous, value];
}

interface RunOptions extends GlobalOptions {
  image: string;
  guest?: string;
  executionMode?: string;
  accelerator?: string;
  provider: string[];
  virtaxOptions?: string;
  vcpus?: string;
  leaseUser?: string;
  port: string[];
  cpuSeconds?: string;
  memoryMib?: string;
  workingDir?: string;
  name?: string;
  tag: string[];
  env: string[];
  timeout?: string;
  networkPolicy?: 'allow-all' | 'deny-all';
  user?: string;
}

export function registerRunCommand(program: Command, remoteArgv: string[]): void {
  program
    .command('run')
    .description('Create a sandbox, run a command, then stop it (usage: sandbox run --image <ref> -- <cmd> [args...])')
    .option('--guest <os/arch>', 'guest platform, e.g. darwin/arm64')
    .option('--execution-mode <mode>', 'guest execution mode (native, wasm, or emulated)')
    .option('--accelerator <kind>', 'guest accelerator (metal)')
    .option(
      '--provider <kind>',
      'preferred provider kind (repeatable; virtax and wasmkernel must be the only one)',
      collectFlag,
      [],
    )
    .option('--port <number>', 'expose a guest port (repeatable, distinct ports from 1 to 65535)', collectFlag, [])
    .option('--cpu-seconds <n>', 'CPU seconds quota')
    .option('--virtax-options <file>', 'JSON file with native.virtax settings for --provider virtax')
    .option('--vcpus <n>', 'vCPU share (whole cores for Virtax)')
    .option('--lease-user <name>', 'guest user for the image entrypoint')
    .option('--memory-mib <n>', 'memory quota in MiB')
    .option('--working-dir <path>', 'default working directory inside the guest')
    .requiredOption('--image <ref>', 'OCI image reference, e.g. docker.io/library/alpine:latest')
    .option('--name <name>', 'sandbox name')
    .option('--tag <k=v>', 'sandbox tag (repeatable, max 5)', collectFlag, [])
    .option('--env <k=v>', 'environment variable (repeatable)', collectFlag, [])
    .option('--timeout <ms>', 'lease TTL in milliseconds')
    .option('--network-policy <policy>', 'allow-all or deny-all')
    .option('--user <name>', 'run as this sandbox user')
    .action(async (opts: RunOptions, command: Command) => {
      if (remoteArgv.length === 0) {
        throw new Error('missing remote command: usage `sandbox run --image <ref> -- <cmd> [args...]`');
      }
      const [cmd, ...args] = remoteArgv;
      if (opts.guest === undefined && (opts.executionMode !== undefined || opts.accelerator !== undefined)) {
        throw new Error('--execution-mode and --accelerator require --guest');
      }
      const parts = opts.guest?.split('/');
      if (parts !== undefined && parts.length !== 2) throw new Error('--guest requires os/architecture');
      const guest =
        parts === undefined
          ? undefined
          : guestTargetSchema.parse({
              os: parts[0],
              architecture: parts[1],
              execution_mode: opts.executionMode,
              accelerator: opts.accelerator,
            });
      const ports = parsePorts(opts.port);
      const providers = opts.provider.map((value) => providerKindSchema.parse(value));
      const wasmkernelOnly = requireSoleProvider(providers, 'wasmkernel');
      const virtax = await virtaxLeaseOptions(providers, opts.networkPolicy, opts.virtaxOptions);
      const resource = (value: string | undefined, name: string, fallback: number): number => {
        const parsed = value === undefined ? fallback : Number(value);
        if (!Number.isSafeInteger(parsed) || parsed <= 0) throw new Error(`--${name} requires a positive integer`);
        return parsed;
      };
      const cpu = resource(opts.cpuSeconds, 'cpu-seconds', 3600);
      const memory = resource(opts.memoryMib, 'memory-mib', 512);
      const tags = parseKeyValueFlags(opts.tag, '--tag');
      validateTagCount(tags);
      const env = parseKeyValueFlags(opts.env, '--env');
      const reference = wasmkernelOnly ? parseWasmkernelTemplate(opts.image) : parseImageReference(opts.image);
      const spec =
        opts.cpuSeconds === undefined &&
        opts.memoryMib === undefined &&
        opts.workingDir === undefined &&
        opts.leaseUser === undefined
          ? undefined
          : {
              image: { kind: 'registry' as const, reference },
              workspace: { empty: {} },
              env,
              cpu_seconds: cpu,
              memory_mib: memory,
              user: opts.leaseUser,
              working_dir: opts.workingDir,
            };
      const global = command.optsWithGlobals() as GlobalOptions;
      const { client, tenant } = await connectClient(global);
      try {
        const sandbox = await Sandbox.create(client, {
          tenant: requireTenant(tenant),
          image: spec === undefined ? { kind: 'registry', reference } : undefined,
          spec,
          ports,
          guest,
          providerPref: providers.length === 0 ? undefined : providers,
          name: opts.name,
          tags: Object.keys(tags).length > 0 ? tags : undefined,
          env: spec === undefined && Object.keys(env).length > 0 ? env : undefined,
          timeoutMs: opts.timeout !== undefined ? Number(opts.timeout) : undefined,
          networkPolicy: opts.networkPolicy,
          vcpus: opts.vcpus === undefined ? undefined : Number(opts.vcpus),
          ...virtax,
        });

        let exitCode = 1;
        try {
          const result = await sandbox.runCommand({ cmd, args, user: opts.user });
          process.stdout.write(result.stdout());
          process.stderr.write(result.stderr());
          exitCode = result.exitCode;
        } finally {
          const release = virtax ? 'delete' : 'stop';
          try {
            await sandbox[release]();
          } catch (err) {
            process.stderr.write(`warning: failed to ${release} lease ${sandbox.sandboxId}: ${errorMessage(err)}\n`);
          }
        }
        process.exitCode = exitCode;
      } finally {
        client.close();
      }
    });
}

function errorMessage(err: unknown): string {
  if (err instanceof Error) {
    return err.message;
  }
  return String(err);
}

const SIGNALS: UnixSignal[] = ['term', 'kill', 'int', 'hup', 'quit', 'usr1', 'usr2'];

function assertUnixSignal(value: string): asserts value is UnixSignal {
  if (!(SIGNALS as string[]).includes(value)) {
    throw new Error(`invalid --signal "${value}": expected one of ${SIGNALS.join(', ')}`);
  }
}

export function registerKillCommand(program: Command): void {
  program
    .command('kill <lease-id> <execution-id>')
    .description('Send a signal to a running command')
    .option('--signal <signal>', 'term, kill, int, hup, quit, usr1, or usr2', 'term')
    .action(async (leaseIdArg: string, executionId: string, opts: { signal: string }, command: Command) => {
      assertUnixSignal(opts.signal);
      const global = command.optsWithGlobals() as GlobalOptions;
      const { client } = await connectClient(global);
      try {
        const response = await client.killCommand(leaseId(leaseIdArg), executionId, opts.signal);
        process.stdout.write(`${response.outcome}\n`);
      } finally {
        client.close();
      }
    });
}

export function registerLogsCommand(program: Command): void {
  program
    .command('logs <lease-id> <execution-id>')
    .description(
      'Print stdout/stderr for a command. Without --follow this is post-hoc only: it replays the two buffered ' +
        'chunks captured at completion, there is no live streaming. --follow requires the execution to have ' +
        'been started with `sandbox exec --stream` (i.e. wire `stream_output: true`); otherwise no chunks were ' +
        'ever published to the evidence stream, and --follow silently falls back to printing the same post-hoc ' +
        'output once the command completes.',
    )
    .option('--poll-interval-ms <ms>', 'polling interval while waiting for completion', '200')
    .option(
      '--follow',
      'live-tail the command output from the evidence stream as it runs, in addition to the post-hoc summary ' +
        'printed once the command completes',
    )
    .action(
      async (
        leaseIdArg: string,
        executionId: string,
        opts: { pollIntervalMs: string; follow?: boolean },
        command: Command,
      ) => {
        const global = command.optsWithGlobals() as GlobalOptions;
        const { client } = await connectClient(global);
        try {
          if (opts.follow) {
            await followLogs(client, leaseIdArg, executionId, Number(opts.pollIntervalMs));
            return;
          }
          const intervalMs = Number(opts.pollIntervalMs);
          for (;;) {
            const response = await client.pollCommand(leaseId(leaseIdArg), executionId);
            if (response.outcome === 'completed') {
              process.stdout.write(Buffer.from(response.stdout));
              process.stderr.write(Buffer.from(response.stderr));
              process.exitCode = response.exit_code;
              return;
            }
            if (response.outcome === 'not_found') {
              throw new Error(`execution ${executionId} not found`);
            }
            await new Promise((resolve) => setTimeout(resolve, intervalMs));
          }
        } finally {
          client.close();
        }
      },
    );
}

/**
 * `--follow` cannot faithfully reconstruct a `Command.stream()` handle:
 * `Command.stream()` requires the in-process `Command` instance's own
 * `streaming` flag (set only at `runCommand()` construction time), and there
 * is no wire call to retrospectively ask "was execution X started with
 * stream_output?" for an execution id captured from a prior, possibly
 * different, CLI invocation. So this reads the lease's evidence stream
 * directly, filtering for this execution's `command.<execution_id>` chunks
 * exactly as `Command.stream()` does internally, while a concurrent poll
 * loop watches for completion via `pollCommand` and ends the tail once the
 * command finishes (printing the same post-hoc summary the non-follow path
 * prints). If the execution was not started with `--stream`, no chunks ever
 * arrive on the evidence stream; that is expected and silent, not an error.
 */
async function followLogs(
  client: Awaited<ReturnType<typeof connectClient>>['client'],
  leaseIdArg: string,
  executionId: string,
  pollIntervalMs: number,
): Promise<void> {
  process.stderr.write(
    '--follow only shows live output for executions started with `sandbox exec --stream`; ' +
      'otherwise only the post-hoc summary below will appear once the command completes.\n',
  );

  const suffix = `command.${executionId}`;
  const lease = leaseId(leaseIdArg);

  // Fire-and-forget: the caller's `finally { client.close(); }` ends the
  // underlying evidence-stream queue once we return below, which naturally
  // terminates this for-await loop without needing an explicit unsubscribe
  // (the wire protocol has none).
  void (async () => {
    for await (const event of client.evidenceStream(lease)) {
      if (event.subjectSuffix !== suffix) {
        continue;
      }
      const text = typeof event.payload === 'string' ? event.payload : new TextDecoder().decode(event.payload);
      const chunk = JSON.parse(text) as { stream: 'stdout' | 'stderr'; data: number[] };
      const bytes = Buffer.from(chunk.data);
      if (chunk.stream === 'stdout') {
        process.stdout.write(bytes);
      } else {
        process.stderr.write(bytes);
      }
    }
  })();

  for (;;) {
    const response = await client.pollCommand(lease, executionId);
    if (response.outcome === 'completed') {
      process.stdout.write(Buffer.from(response.stdout));
      process.stderr.write(Buffer.from(response.stderr));
      process.exitCode = response.exit_code;
      return;
    }
    if (response.outcome === 'not_found') {
      throw new Error(`execution ${executionId} not found`);
    }
    await new Promise((resolve) => setTimeout(resolve, pollIntervalMs));
  }
}
