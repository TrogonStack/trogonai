import { spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { constants, type Stats } from 'node:fs';
import {
  chmod,
  cp,
  lstat,
  mkdir,
  mkdtemp,
  open,
  readFile,
  readdir,
  readlink,
  rm,
  symlink,
  writeFile,
} from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { basename, dirname, isAbsolute, join, relative, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

import { z } from 'zod';

const nativeTargetSchema = z.enum([
  'x86_64-unknown-linux-gnu',
  'aarch64-unknown-linux-gnu',
  'x86_64-apple-darwin',
  'aarch64-apple-darwin',
]);
const hostTarget = `${process.arch === 'arm64' ? 'aarch64' : process.arch === 'x64' ? 'x86_64' : 'unsupported'}-${process.platform === 'darwin' ? 'apple-darwin' : process.platform === 'linux' ? 'unknown-linux-gnu' : 'unsupported'}`;

export const packageConfigSchema = z.strictObject({
  schemaVersion: z.literal(1),
  target: nativeTargetSchema.default(() => nativeTargetSchema.parse(hostTarget)),
  binaries: z.strictObject({
    server: z.string().min(1),
    cli: z.string().min(1).optional(),
    mcp: z.string().min(1).optional(),
  }),
  outputDirectory: z
    .string()
    .min(1)
    .refine(
      (value) => !isAbsolute(value) && !value.split(/[\\/]/).includes('..') && !value.includes('\0'),
      'Output must stay below the configuration directory',
    ),
  ciObservation: z
    .strictObject({
      url: z.url().regex(/^https:\/\/github\.com\/[A-Za-z0-9_.-]+\/[A-Za-z0-9_.-]+\/actions\/runs\/\d+$/),
      commit: z.string().regex(/^[a-f0-9]{40}$/),
      status: z.enum(['pending', 'passed', 'failed']),
      observedAt: z.iso.datetime(),
    })
    .optional(),
});

const fingerprintSchema = z.string().regex(/^[a-f0-9]{64}$/);
export const packageReportSchema = z.strictObject({
  schemaVersion: z.literal(1),
  target: nativeTargetSchema,
  source: z.strictObject({
    commit: z.string().regex(/^[a-f0-9]{40}$/),
    tree: z.string().regex(/^[a-f0-9]{40}$/),
    dirty: z.boolean(),
    changesSha256: fingerprintSchema,
  }),
  binarySourceLink: z.literal('unverified'),
  acceptance: z.strictObject({
    mode: z.literal('mock'),
    nativeGateway: z.literal('not-run'),
    report: z.literal('acceptance.json'),
  }),
  ciObservation: packageConfigSchema.shape.ciObservation,
  ciObservationTrust: z.literal('operator-supplied; not verified by packaging'),
  artifacts: z.array(z.strictObject({ path: z.string(), sha256: fingerprintSchema })),
  symlinks: z.array(z.strictObject({ path: z.string(), target: z.string() })),
});

const packageRoot = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const workspaceRoot = resolve(packageRoot, '../..');
const hash = (data: string | Uint8Array) => createHash('sha256').update(data).digest('hex');

export async function stripPackageManagerMetadata(hosting: string): Promise<void> {
  const deployed = resolve(hosting);
  const modules = join(deployed, 'node_modules');
  for (const metadata of ['.modules.yaml', '.pnpm/lock.yaml', '.pnpm-workspace-state-v1.json']) {
    await rm(join(modules, metadata), { force: true });
  }
  const self = join(modules, '.pnpm/node_modules/@trogonai/board-acceptance');
  try {
    if ((await lstat(self)).isSymbolicLink()) {
      await rm(self);
      await symlink(relative(dirname(self), deployed), self);
    }
  } catch (error) {
    if (!(error instanceof Error && 'code' in error && error.code === 'ENOENT')) throw error;
  }
  async function stripShims(directory: string): Promise<void> {
    for (const entry of await readdir(directory, { withFileTypes: true })) {
      const path = join(directory, entry.name);
      if (entry.name === '.bin' && basename(directory) === 'node_modules')
        await rm(path, { recursive: true, force: true });
      else if (entry.isDirectory()) await stripShims(path);
    }
  }
  await stripShims(modules);
}

export async function reserveOutputDirectory(configDirectory: string, outputDirectory: string): Promise<string> {
  const validated = packageConfigSchema.shape.outputDirectory.parse(outputDirectory);
  let parent = resolve(configDirectory);
  for (const segment of validated.split(/[\\/]/).slice(0, -1)) {
    parent = join(parent, segment);
    try {
      if ((await lstat(parent)).isSymbolicLink()) throw new Error('Output parent must not be a symlink');
    } catch (error) {
      if (!(error instanceof Error && 'code' in error && error.code === 'ENOENT')) throw error;
    }
  }
  const output = resolve(configDirectory, validated);
  await mkdir(dirname(output), { recursive: true });
  await mkdir(output);
  return output;
}

function command(program: string, args: string[], cwd: string, allowFailure = false): string {
  if (program === 'pnpm')
    args = ['--config.verify-deps-before-run=false', '--config.offline=true', '--config.frozen-lockfile=true', ...args];
  const result = spawnSync(program, args, {
    cwd,
    encoding: 'utf8',
    env: { ...process.env, npm_config_offline: 'true', npm_config_frozen_lockfile: 'true', COPYFILE_DISABLE: '1' },
  });
  if (result.status !== 0 && !allowFailure)
    throw new Error(`${program} failed; check installed dependencies and command prerequisites`);
  return result.stdout.trim();
}

export function validateNativeBinary(bytes: Uint8Array, target: z.infer<typeof packageConfigSchema>['target']): void {
  const data = Buffer.from(bytes);
  const arm = target.startsWith('aarch64');
  const linux = target.endsWith('linux-gnu');
  const valid = linux
    ? data.length >= 20 &&
      data.subarray(0, 4).equals(Buffer.from([0x7f, 0x45, 0x4c, 0x46])) &&
      data[4] === 2 &&
      data[5] === 1 &&
      data.readUInt16LE(18) === (arm ? 183 : 62)
    : data.length >= 8 &&
      data.readUInt32LE(0) === 0xfeedfacf &&
      data.readUInt32LE(4) === (arm ? 0x0100000c : 0x01000007);
  if (!valid) throw new Error('Native binary format does not match the configured target');
}

async function readRegularFile(path: string, expected?: Stats): Promise<Buffer> {
  const file = await open(path, constants.O_RDONLY | constants.O_NOFOLLOW | constants.O_NONBLOCK);
  try {
    const info = await file.stat();
    if (!info.isFile()) throw new Error('Expected a regular file');
    if (expected && (info.dev !== expected.dev || info.ino !== expected.ino))
      throw new Error('File changed during inspection');
    return await file.readFile();
  } finally {
    await file.close();
  }
}

async function sourceBytes(path: string): Promise<string | Buffer> {
  try {
    return await readRegularFile(path);
  } catch (error) {
    if (error instanceof Error && 'code' in error && error.code === 'ELOOP') return readlink(path);
    throw error;
  }
}

export async function checksums(
  directory: string,
  root = directory,
  links?: { path: string; target: string }[],
): Promise<{ path: string; sha256: string }[]> {
  const result: { path: string; sha256: string }[] = [];
  for (const name of (await readdir(directory)).sort()) {
    const file = join(directory, name);
    const info = await lstat(file);
    if (info.isSymbolicLink()) {
      const link = await readlink(file);
      const destination = relative(root, resolve(dirname(file), link));
      if (isAbsolute(link) || destination === '..' || destination.startsWith('../'))
        throw new Error('Bundle contains a symlink outside its root');
      links?.push({ path: relative(root, file), target: link });
      continue;
    }
    if (info.isDirectory()) result.push(...(await checksums(file, root, links)));
    else if (info.isFile())
      result.push({ path: relative(root, file), sha256: hash(await readRegularFile(file, info)) });
    else throw new Error('Bundle contains an unsupported filesystem entry');
  }
  return result;
}

async function sourceIdentity(repository: string): Promise<z.infer<typeof packageReportSchema>['source']> {
  const changes = command('git', ['diff', '--binary', 'HEAD'], repository);
  const untracked = command('git', ['ls-files', '--others', '--exclude-standard', '-z'], repository)
    .split('\0')
    .filter(Boolean)
    .sort();
  const changesFingerprint = createHash('sha256').update(changes);
  for (const name of untracked) {
    const path = join(repository, name);
    const bytes = await sourceBytes(path);
    changesFingerprint.update(JSON.stringify({ path: name, sha256: hash(bytes) }) + '\n');
  }
  return {
    commit: command('git', ['rev-parse', 'HEAD'], repository),
    tree: command('git', ['rev-parse', 'HEAD^{tree}'], repository),
    dirty: Boolean(changes || untracked.length),
    changesSha256: changesFingerprint.digest('hex'),
  };
}

export async function packageAcceptance(
  input: unknown,
  configDirectory: string,
): Promise<{ archive: string; sha256: string }> {
  const config = packageConfigSchema.parse(input);
  if (config.target !== hostTarget) throw new Error('Packaging is verified only for the current host target');
  const repository = command('git', ['rev-parse', '--show-toplevel'], workspaceRoot);
  const source = await sourceIdentity(repository);
  const output = await reserveOutputDirectory(configDirectory, config.outputDirectory);
  const staging = await mkdtemp(join(tmpdir(), 'board-acceptance-'));
  try {
    const bundle = join(staging, 'board');
    await mkdir(join(bundle, 'bin'), { recursive: true });
    for (const [role, name] of [
      ['server', 'board-server'],
      ['cli', 'board'],
      ['mcp', 'board-mcp'],
    ] as const) {
      const file = config.binaries[role];
      if (file === undefined) continue;
      const bytes = await readFile(resolve(configDirectory, file));
      validateNativeBinary(bytes, config.target);
      await writeFile(join(bundle, 'bin', name), bytes);
      await chmod(join(bundle, 'bin', name), 0o755);
    }
    command('pnpm', ['--filter', '@trogonai/board-hosting', 'build'], workspaceRoot);
    const hosting = join(bundle, 'hosting');
    command('pnpm', ['--filter', '@trogonai/board-acceptance', 'deploy', '--prod', '--legacy', hosting], workspaceRoot);
    await stripPackageManagerMetadata(hosting);
    command(
      process.execPath,
      [
        'scripts/acceptance.ts',
        '--report',
        '../acceptance.json',
        '--source-revision',
        source.commit,
        '--source-dirty',
        String(source.dirty),
      ],
      hosting,
      true,
    );
    const { acceptanceReportSchema } = await import('./acceptance.ts');
    const acceptance = acceptanceReportSchema.parse(
      JSON.parse(await readFile(join(bundle, 'acceptance.json'), 'utf8')),
    );
    if (acceptance.source.revision !== source.commit || acceptance.source.dirty !== source.dirty)
      throw new Error('Acceptance source metadata does not match the packaged source');
    await writeFile(join(output, 'acceptance.json'), JSON.stringify(acceptance, null, 2) + '\n');
    if (acceptance.mode !== 'mock' || acceptance.status !== 'passed')
      throw new Error('Packaged mock acceptance did not pass');
    await writeFile(
      join(bundle, 'gateway.env.example'),
      [
        'BOARD_TENANT=',
        'BOARD_NATS_URL=',
        'BOARD_NATS_CREDS=',
        'BOARD_OIDC_ISSUER=',
        'BOARD_OIDC_AUDIENCE=',
        'BOARD_SPICEDB_ENDPOINT=',
        'BOARD_SPICEDB_TOKEN=',
        'BOARD_LISTEN=127.0.0.1:8080',
      ].join('\n') + '\n',
    );
    await cp(join(repository, 'docs/how-to/board/package-and-verify.md'), join(bundle, 'DEPLOYMENT.md'));
    for (const document of ['run-for-a-tenant.md', 'protocol-compatibility.md']) {
      await cp(join(repository, 'docs/how-to/board', document), join(bundle, document));
    }
    await mkdir(join(bundle, 'config'));
    for (const name of ['permissions.zed', 'caller-acl.json']) {
      await cp(join(repository, 'rsworkspace/crates/board/board-server', name), join(bundle, 'config', name));
    }
    const symlinks: { path: string; target: string }[] = [];
    const artifacts = await checksums(bundle, bundle, symlinks);
    const report = packageReportSchema.parse({
      schemaVersion: 1,
      target: config.target,
      source,
      binarySourceLink: 'unverified',
      acceptance: { mode: 'mock', nativeGateway: 'not-run', report: 'acceptance.json' },
      ciObservation: config.ciObservation,
      ciObservationTrust: 'operator-supplied; not verified by packaging',
      artifacts,
      symlinks,
    });
    await writeFile(join(bundle, 'provenance.json'), JSON.stringify(report, null, 2) + '\n');
    await writeFile(
      join(bundle, 'config.schema.json'),
      JSON.stringify(z.toJSONSchema(packageConfigSchema), null, 2) + '\n',
    );
    const files = await checksums(bundle);
    await writeFile(join(bundle, 'SHA256SUMS'), files.map((file) => `${file.sha256}  ${file.path}`).join('\n') + '\n');
    const archive = `board-acceptance-${config.target}.tar.gz`;
    if (JSON.stringify(source) !== JSON.stringify(await sourceIdentity(repository)))
      throw new Error('Source changed during packaging');
    command('tar', ['-czf', join(output, archive), '-C', staging, 'board'], repository);
    if (JSON.stringify(source) !== JSON.stringify(await sourceIdentity(repository))) {
      await rm(join(output, archive));
      throw new Error('Source changed during archive assembly');
    }
    const sha256 = hash(await readFile(join(output, archive)));
    await writeFile(join(output, `${archive}.sha256`), `${sha256}  ${archive}\n`);
    return z.strictObject({ archive: z.string(), sha256: fingerprintSchema }).parse({ archive, sha256 });
  } finally {
    await rm(staging, { recursive: true, force: true });
  }
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  try {
    const args = z.tuple([z.literal('--config'), z.string().min(1)]).parse(process.argv.slice(2));
    const configPath = resolve(args[1]);
    const result = await packageAcceptance(JSON.parse(await readFile(configPath, 'utf8')), dirname(configPath));
    process.stdout.write(JSON.stringify(result) + '\n');
  } catch (error) {
    process.stderr.write(
      error instanceof z.ZodError
        ? 'Invalid packaging command or configuration\n'
        : 'Packaging failed; verify artifact formats, installed dependencies and an unused output directory\n',
    );
    process.exitCode = 1;
  }
}
