import {
  guestTargetSchema,
  leaseId,
  Sandbox,
  wireSystemTimeToDate,
  type NetworkPolicy,
  type ProviderKind,
  type SandboxSpec,
} from '@trogonai/sandbox-ws-client';
import { Command } from 'commander';

import { connectClient, requireTenant, type GlobalOptions } from '../context.js';
import {
  isoFromWireSystemTime,
  isoFromUnixSeconds,
  printJson,
  printLeaseGranted,
  printTable,
  relativeTimeFromUnixSeconds,
  summarizeImage,
} from '../output.js';
import {
  parseCelestoMemoryMib,
  parseCelestoTemplate,
  parseImageReference,
  parseInstaboxTemplate,
  parseKeyValueFlags,
  parseWasmkernelTemplate,
  requireSoleProvider,
  validateTagCount,
  virtaxLeaseOptions,
} from '../parsing.js';
import { parsePorts } from '../ports.js';
import { readNativeSnapshot } from '../snapshot-input.js';
import { readWorkspaceReservation, type WorkspaceReservation } from '../workspace-reservation.js';

const PROVIDER_KINDS: ProviderKind[] = [
  'k8s_micro_vm',
  'subprocess',
  'local_docker',
  'daytona',
  'modal',
  'e2b',
  'vercel',
  'space',
  'agent37',
  'instabox',
  'celesto',
  'virtax',
  'docker_sandboxes',
  'hyperlight',
  'v8_wasm',
  'wasmcloud',
  'wasmkernel',
  'darwin_vm',
  'kube_virt',
  'azure_container_apps',
  'substrate',
  'firecracker',
  'mock',
];

const DARWIN_RELAY_ENDPOINTS = {
  model: '192.0.2.1:8180',
  gitFetch: '192.0.2.1:8181',
  gitPush: '192.0.2.1:8182',
} as const;

function assertProviderKind(value: string): asserts value is ProviderKind {
  if (!(PROVIDER_KINDS as string[]).includes(value)) {
    throw new Error(`invalid --provider "${value}": expected one of ${PROVIDER_KINDS.join(', ')}`);
  }
}

interface CreateOptions extends GlobalOptions {
  image?: string;
  fromSnapshot?: string;
  port: string[];
  name?: string;
  tag: string[];
  env: string[];
  timeout?: string;
  networkPolicy?: 'allow-all' | 'deny-all';
  cpuSeconds?: string;
  requireCpuTimeLimit?: boolean;
  memoryMib?: string;
  workingDir?: string;
  provider: string[];
  virtaxOptions?: string;
  allowSuspend?: boolean;
  vcpus?: string;
  user?: string;
  guest?: string;
  executionMode?: string;
  accelerator?: string;
  workspaceReservation?: string;
  darwinModelRelay?: boolean;
  darwinGitFetchRelay?: boolean;
  darwinGitPushRelay?: boolean;
  /** Commander sets these false for `--no-monitoring` / `--no-snapshots`. */
  monitoring: boolean;
  snapshots: boolean;
  detachJson?: boolean;
}

function checkManagedWorkspaceOptions(opts: CreateOptions): void {
  if (opts.name !== undefined) {
    throw new Error('--workspace-reservation cannot be combined with --name');
  }
  if (opts.provider.some((provider) => provider !== 'darwin_vm')) {
    throw new Error('--workspace-reservation requires the darwin_vm provider');
  }
  if (
    (opts.guest !== undefined && opts.guest !== 'darwin/arm64') ||
    (opts.executionMode !== undefined && opts.executionMode !== 'native')
  ) {
    throw new Error('--workspace-reservation requires a native darwin/arm64 guest');
  }
  if (opts.networkPolicy !== undefined && opts.networkPolicy !== 'deny-all') {
    throw new Error('--workspace-reservation requires --network-policy deny-all');
  }
}

export function registerCreateCommand(program: Command): void {
  program
    .command('create')
    .description('Create a new sandbox lease')
    .option('--image <ref>', 'OCI image reference, or the configured template with --provider instabox')
    .option('--from-snapshot <file>', 'provider-native snapshot receipt or reference JSON file')
    .option('--port <number>', 'expose a guest port (repeatable, distinct ports from 1 to 65535)', collectFlag, [])
    .option('--name <name>', 'sandbox name (persistent identity across forks/restarts)')
    .option('--tag <k=v>', 'sandbox tag (repeatable, max 5)', collectFlag, [])
    .option('--env <k=v>', 'environment variable (repeatable)', collectFlag, [])
    .option('--timeout <ms>', 'lease TTL in milliseconds')
    .option('--network-policy <policy>', 'allow-all or deny-all')
    .option('--darwin-model-relay', 'allow only the configured Darwin worker model relay')
    .option('--darwin-git-fetch-relay', 'allow the managed Darwin workspace Git fetch relay')
    .option('--darwin-git-push-relay', 'allow the managed Darwin workspace Git push relay')
    .option('--cpu-seconds <n>', 'CPU seconds quota')
    .option(
      '--require-cpu-time-limit',
      'require cumulative CPU time enforcement; native Darwin currently refuses this requirement',
    )
    .option('--virtax-options <file>', 'JSON file with native.virtax settings for --provider virtax')
    .option('--allow-suspend', 'allow memory capture for suspension on Virtax (disabled by default)')
    .option('--vcpus <n>', 'vCPU share (whole cores for Virtax)')
    .option('--user <name>', 'guest user for the image entrypoint')
    .option('--memory-mib <n>', 'memory quota in MiB')
    .option('--working-dir <path>', 'default working directory inside the guest')
    .option('--workspace-reservation <file>', 'mount the workspace from a local Darwin slot reservation JSON file')
    .option('--guest <os/arch>', 'guest platform, e.g. darwin/arm64')
    .option('--execution-mode <mode>', 'guest execution mode (native, wasm, or emulated)')
    .option('--accelerator <kind>', 'guest accelerator (metal)')
    .option(
      '--provider <kind>',
      'preferred provider kind (repeatable; celesto, virtax and wasmkernel must be the only one)',
      collectFlag,
      [],
    )
    .option('--no-monitoring', 'purge the lease command history when it ends')
    .option('--no-snapshots', 'refuse every snapshot, fork or persistence capture of the lease')
    .option('--detach-json', 'print the full LeaseGranted JSON')
    .action(async (opts: CreateOptions, command: Command) => {
      const global = command.optsWithGlobals() as GlobalOptions;
      if ((opts.image === undefined) === (opts.fromSnapshot === undefined)) {
        throw new Error('set exactly one of --image or --from-snapshot');
      }
      if (opts.fromSnapshot !== undefined && opts.workspaceReservation !== undefined) {
        throw new Error('--from-snapshot cannot be combined with --workspace-reservation');
      }
      const ports = parsePorts(opts.port);
      const virtax = await virtaxLeaseOptions(opts.provider, opts.networkPolicy, opts.virtaxOptions);
      if (opts.allowSuspend && !virtax) throw new Error('--allow-suspend requires --provider virtax');
      if (opts.allowSuspend && !opts.snapshots) throw new Error('--allow-suspend conflicts with --no-snapshots');
      const snapshot = opts.fromSnapshot === undefined ? undefined : await readNativeSnapshot(opts.fromSnapshot);
      if (snapshot !== undefined && opts.provider.some((provider) => provider !== snapshot.reference.provider)) {
        throw new Error('--provider must match the snapshot provider');
      }
      const relayEndpoints = [
        ...(opts.darwinModelRelay ? [DARWIN_RELAY_ENDPOINTS.model] : []),
        ...(opts.darwinGitFetchRelay ? [DARWIN_RELAY_ENDPOINTS.gitFetch] : []),
        ...(opts.darwinGitPushRelay ? [DARWIN_RELAY_ENDPOINTS.gitPush] : []),
      ];
      const hasDarwinRelay = relayEndpoints.length > 0;
      if (hasDarwinRelay && opts.networkPolicy !== undefined) {
        throw new Error('Darwin relay options cannot be combined with --network-policy');
      }
      if ((opts.darwinGitFetchRelay || opts.darwinGitPushRelay) && opts.workspaceReservation === undefined) {
        throw new Error('Darwin Git relay options require --workspace-reservation');
      }
      let reservation: WorkspaceReservation | undefined;
      if (opts.workspaceReservation !== undefined) {
        checkManagedWorkspaceOptions(opts);
        reservation = await readWorkspaceReservation(opts.workspaceReservation);
      }
      const guestName = reservation === undefined ? opts.guest : 'darwin/arm64';
      if (
        hasDarwinRelay &&
        (guestName !== 'darwin/arm64' ||
          (opts.executionMode !== undefined && opts.executionMode !== 'native') ||
          opts.provider.some((provider) => provider !== 'darwin_vm'))
      ) {
        throw new Error('Each Darwin relay option requires a native darwin/arm64 guest on darwin_vm');
      }
      const executionMode = reservation === undefined && !hasDarwinRelay ? opts.executionMode : 'native';
      if (executionMode !== undefined && guestName === undefined) {
        throw new Error('--execution-mode requires --guest');
      }
      if (opts.accelerator !== undefined && guestName === undefined) {
        throw new Error('--accelerator requires --guest');
      }
      const guestParts = guestName?.split('/');
      if (guestParts !== undefined && guestParts.length !== 2) {
        throw new Error('--guest requires os/architecture');
      }
      const guest =
        guestParts === undefined
          ? undefined
          : guestTargetSchema.parse({
              os: guestParts[0],
              architecture: guestParts[1],
              execution_mode: executionMode,
              accelerator: opts.accelerator,
            });
      const { client, tenant } = await connectClient(global);
      try {
        const tags = parseKeyValueFlags(opts.tag, '--tag');
        validateTagCount(tags);
        const env = parseKeyValueFlags(opts.env, '--env');
        for (const provider of opts.provider) {
          assertProviderKind(provider);
        }
        const celestoOnly = requireSoleProvider(opts.provider, 'celesto');
        const wasmkernelOnly = requireSoleProvider(opts.provider, 'wasmkernel');

        const reference =
          opts.image === undefined
            ? undefined
            : celestoOnly
              ? parseCelestoTemplate(opts.image)
              : opts.provider.includes('instabox')
                ? parseInstaboxTemplate(opts.image)
                : wasmkernelOnly
                  ? parseWasmkernelTemplate(opts.image)
                  : parseImageReference(opts.image);
        const resolvedEnv = Object.keys(env).length > 0 ? env : {};
        const networkPolicy: NetworkPolicy | CreateOptions['networkPolicy'] = hasDarwinRelay
          ? {
              user_defined: {
                rules: [],
                allow_ranges: relayEndpoints,
                deny_ranges: [],
                opaque_tunnels: 'allow',
              },
            }
          : reservation
            ? 'deny-all'
            : opts.networkPolicy;

        const spec: SandboxSpec | undefined =
          reservation !== undefined ||
          celestoOnly ||
          opts.cpuSeconds !== undefined ||
          opts.memoryMib !== undefined ||
          opts.user !== undefined ||
          opts.workingDir !== undefined
            ? {
                image:
                  reference === undefined
                    ? { kind: 'native_snapshot', reference: snapshot!.reference }
                    : { kind: 'registry', reference },
                workspace: reservation ? { host_mount: { path: reservation.path, readonly: false } } : { empty: {} },
                env: resolvedEnv,
                cpu_seconds: opts.cpuSeconds !== undefined ? Number(opts.cpuSeconds) : 3600,
                memory_mib: celestoOnly
                  ? parseCelestoMemoryMib(opts.memoryMib)
                  : opts.memoryMib !== undefined
                    ? Number(opts.memoryMib)
                    : 512,
                user: opts.user,
                working_dir: opts.workingDir ?? (reservation ? '/workspace' : undefined),
              }
            : undefined;

        const sandbox = await Sandbox.create(client, {
          tenant: requireTenant(tenant),
          spec,
          image: spec || reference === undefined ? undefined : { kind: 'registry', reference },
          fromSnapshot: snapshot,
          ports,
          name: opts.name,
          tags: Object.keys(tags).length > 0 ? tags : undefined,
          env: spec ? undefined : Object.keys(env).length > 0 ? env : undefined,
          timeoutMs: opts.timeout !== undefined ? Number(opts.timeout) : undefined,
          networkPolicy,
          guest,
          requiredCapabilities:
            opts.allowSuspend || opts.requireCpuTimeLimit
              ? {
                  ...(opts.requireCpuTimeLimit ? { needs_cpu_time_limit: true } : {}),
                  ...(opts.allowSuspend ? { needs_suspend: 'memory' as const } : {}),
                }
              : undefined,
          providerPref:
            reservation || hasDarwinRelay
              ? ['darwin_vm']
              : celestoOnly
                ? ['celesto']
                : opts.provider.length > 0
                  ? (opts.provider as ProviderKind[])
                  : snapshot === undefined
                    ? undefined
                    : [snapshot.reference.provider],
          monitoring: opts.monitoring,
          snapshots: reservation ? false : opts.snapshots,
          ...(celestoOnly ? { persistent: false } : {}),
          vcpus: opts.vcpus === undefined ? undefined : Number(opts.vcpus),
          ...virtax,
          ...(opts.allowSuspend ? { snapshots: true } : {}),
          ...(reservation ? { idempotencyKey: reservation.id, persistent: false } : {}),
        });

        const granted = {
          lease_id: sandbox.sandboxId,
          provider: sandbox.provider,
          sandbox_id: sandbox.sandboxId,
          evidence_subject: '',
          deadline: { secs_since_epoch: Math.floor(sandbox.deadline.getTime() / 1000), nanos_since_epoch: 0 },
        };

        if (opts.detachJson || global.json) {
          printJson(granted);
        } else {
          printLeaseGranted(granted);
        }
      } finally {
        client.close();
      }
    });
}

function collectFlag(value: string, previous: string[]): string[] {
  return [...previous, value];
}

export function registerListCommand(program: Command): void {
  program
    .command('list')
    .alias('ls')
    .description('List sandbox leases')
    .action(async (_opts: unknown, command: Command) => {
      const global = command.optsWithGlobals() as GlobalOptions;
      const { client } = await connectClient(global);
      try {
        const { leases } = await client.listLeases();
        if (global.json) {
          printJson(leases);
          return;
        }
        printTable(
          ['LEASE ID', 'PROVIDER', 'IMAGE', 'STATE', 'STARTED', 'TTL(s)'],
          leases.map((lease) => [
            lease.lease_id,
            lease.provider,
            summarizeImage(lease.image),
            lease.state,
            `${relativeTimeFromUnixSeconds(lease.started_at)} (${isoFromUnixSeconds(lease.started_at)})`,
            String(lease.ttl_seconds),
          ]),
        );
      } finally {
        client.close();
      }
    });
}

export function registerForkCommand(program: Command): void {
  program
    .command('fork <lease-id>')
    .description('Fork an existing sandbox lease into a new one')
    .option('--idempotency-key <key>', 'reuse an existing fork for this caller-selected key')
    .option('--timeout <ms>', 'new lease TTL in milliseconds')
    .action(async (leaseIdArg: string, opts: { timeout?: string; idempotencyKey?: string }, command: Command) => {
      const global = command.optsWithGlobals() as GlobalOptions;
      const { client } = await connectClient(global);
      try {
        const sandbox = await Sandbox.fork(client, {
          sourceSandbox: leaseId(leaseIdArg),
          idempotencyKey: opts.idempotencyKey,
          timeoutMs: opts.timeout !== undefined ? Number(opts.timeout) : undefined,
        });
        const granted = {
          lease_id: sandbox.sandboxId,
          provider: sandbox.provider,
          sandbox_id: sandbox.sandboxId,
          evidence_subject: '',
          deadline: { secs_since_epoch: Math.floor(sandbox.deadline.getTime() / 1000), nanos_since_epoch: 0 },
        };
        if (global.json) {
          printJson(granted);
        } else {
          printLeaseGranted(granted);
        }
      } finally {
        client.close();
      }
    });
}

export function registerStopCommand(program: Command): void {
  program
    .command('stop <lease-id>')
    .description('Stop a sandbox lease')
    .action(async (leaseIdArg: string, _opts: unknown, command: Command) => {
      const global = command.optsWithGlobals() as GlobalOptions;
      const { client } = await connectClient(global);
      try {
        await client.stopLease(leaseId(leaseIdArg));
        process.stdout.write(`stopped ${leaseIdArg}\n`);
      } finally {
        client.close();
      }
    });
}

export function registerRemoveCommand(program: Command): void {
  program
    .command('remove [lease-id]')
    .alias('rm')
    .description('Delete a sandbox lease')
    .option('--workspace-reservation <file>', 'confirm teardown against a local Darwin slot reservation JSON file')
    .action(async (leaseIdArg: string | undefined, opts: { workspaceReservation?: string }, command: Command) => {
      const global = command.optsWithGlobals() as GlobalOptions;
      const reservation =
        opts.workspaceReservation === undefined ? undefined : await readWorkspaceReservation(opts.workspaceReservation);
      const target = leaseIdArg === undefined ? reservation : { leaseId: leaseId(leaseIdArg) };
      if (target === undefined) {
        throw new Error('remove requires a lease ID or --workspace-reservation');
      }
      const { client } = await connectClient(global);
      try {
        const response =
          'leaseId' in target
            ? await client.deleteLease(target.leaseId, reservation && { creationKey: reservation.id })
            : await client.deleteWorkspaceReservation(target.id, target.path);
        const confirmedLeaseId = 'leaseId' in target ? target.leaseId : response.lease_id;
        if (response.outcome !== 'deleted' || confirmedLeaseId === undefined) {
          throw new Error('sandbox did not confirm the lease was deleted');
        }
        if (global.json) {
          printJson({ lease_id: confirmedLeaseId, outcome: 'deleted' });
        } else {
          process.stdout.write(`removed ${confirmedLeaseId}\n`);
        }
      } finally {
        client.close();
      }
    });
}

export function registerExtendCommand(program: Command): void {
  program
    .command('extend <lease-id>')
    .description('Extend a sandbox lease timeout')
    .requiredOption('--by <ms>', 'additional time in milliseconds')
    .action(async (leaseIdArg: string, opts: { by: string }, command: Command) => {
      const global = command.optsWithGlobals() as GlobalOptions;
      const { client } = await connectClient(global);
      try {
        const additionalSeconds = Math.ceil(Number(opts.by) / 1000);
        const response = await client.extendLeaseTimeout(leaseId(leaseIdArg), additionalSeconds);
        const deadline = wireSystemTimeToDate(response.new_deadline);
        process.stdout.write(`new deadline: ${deadline.toISOString()}\n`);
      } finally {
        client.close();
      }
    });
}

export function registerDomainCommand(program: Command): void {
  program
    .command('domain <lease-id> <port>')
    .description('Resolve an exposed sandbox port to a direct endpoint or an authenticated preview URL')
    .action(async (leaseIdArg: string, portArg: string, _opts: unknown, command: Command) => {
      const global = command.optsWithGlobals() as GlobalOptions;
      const { client } = await connectClient(global);
      try {
        const port = Number(portArg);
        const response = await client.getSandboxDomain(leaseId(leaseIdArg), port);
        if (response.outcome === 'available' || response.outcome === 'preview_only') {
          if (global.json) {
            printJson(response);
          } else {
            process.stdout.write(`${response.outcome === 'preview_only' ? response.url : response.endpoint}\n`);
          }
          return;
        }
        if (response.outcome === 'port_not_exposed') {
          throw new Error(`port ${port} is not exposed on sandbox ${leaseIdArg}`);
        }
        if (response.outcome === 'unsupported') {
          throw new Error(`sandbox ${leaseIdArg}'s provider does not support sandbox domain resolution`);
        }
        throw new Error(`domain resolution for port ${port} denied on sandbox ${leaseIdArg}`);
      } finally {
        client.close();
      }
    });
}

export function registerGetCommand(program: Command): void {
  program
    .command('get <name>')
    .description('Look up a sandbox lease by its tenant-scoped --name')
    .action(async (name: string, _opts: unknown, command: Command) => {
      const global = command.optsWithGlobals() as GlobalOptions;
      const { client } = await connectClient(global);
      try {
        const response = await client.getLeaseByName(name);
        if (response.outcome === 'not_found') {
          throw new Error(`sandbox with name "${name}" not found`);
        }
        const row = response.row;
        if (global.json) {
          printJson(row);
          return;
        }
        process.stdout.write(`lease: ${row.lease_id}\n`);
        process.stdout.write(`tenant: ${row.tenant}\n`);
        process.stdout.write(`provider: ${row.provider}\n`);
        process.stdout.write(`status: ${row.status}\n`);
        process.stdout.write(`created_at: ${isoFromWireSystemTime(row.created_at)}\n`);
        process.stdout.write(`deadline: ${isoFromWireSystemTime(row.deadline)}\n`);
        if (row.name) {
          process.stdout.write(`name: ${row.name}\n`);
        }
      } finally {
        client.close();
      }
    });
}
