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
  rename,
  rm,
  symlink,
  writeFile,
} from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { basename, dirname, isAbsolute, join, relative, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

import { z } from 'zod';

import { PackagingError, packagingFailure, type PackagingErrorCode } from './packaging-error.ts';
import { captureSource, sourceSchema } from './source-snapshot.ts';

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
  source: sourceSchema,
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

async function outputPath(configDirectory: string, outputDirectory: string): Promise<string> {
  const validated = packageConfigSchema.shape.outputDirectory.parse(outputDirectory);
  let parent = resolve(configDirectory);
  for (const segment of validated.split(/[\\/]/).slice(0, -1)) {
    parent = join(parent, segment);
    try {
      if ((await lstat(parent)).isSymbolicLink()) throw new PackagingError('output_parent_symlink');
    } catch (error) {
      if (!(error instanceof Error && 'code' in error && error.code === 'ENOENT')) throw error;
    }
  }
  const output = resolve(configDirectory, validated);
  await mkdir(dirname(output), { recursive: true });
  return output;
}

export async function reserveOutputDirectory(configDirectory: string, outputDirectory: string): Promise<string> {
  const output = await outputPath(configDirectory, outputDirectory);
  try {
    await mkdir(output);
  } catch (error) {
    if (error instanceof Error && 'code' in error && error.code === 'EEXIST') throw new PackagingError('output_exists');
    throw error;
  }
  return output;
}

function command(program: string, args: string[], cwd: string, code: PackagingErrorCode, allowFailure = false) {
  if (program === 'pnpm')
    args = ['--config.verify-deps-before-run=false', '--config.offline=true', '--config.frozen-lockfile=true', ...args];
  const result = spawnSync(program, args, {
    cwd,
    encoding: 'utf8',
    maxBuffer: 64 * 1024 * 1024,
    env: { ...process.env, npm_config_offline: 'true', npm_config_frozen_lockfile: 'true', COPYFILE_DISABLE: '1' },
  });
  if (result.error || result.status === null || (result.status !== 0 && !allowFailure)) throw new PackagingError(code);
  return z
    .strictObject({ stdout: z.string(), status: z.number().int() })
    .parse({ stdout: result.stdout, status: result.status });
}

export function validateNativeBinary(bytes: Uint8Array, target: z.infer<typeof packageConfigSchema>['target']): void {
  const data = Buffer.from(bytes);
  const arm = target.startsWith('aarch64');
  if (!target.endsWith('linux-gnu')) {
    if (data.length < 32 || data.readUInt32LE(0) !== 0xfeedfacf) throw new PackagingError('native_binary_format');
    if (data.readUInt32LE(4) !== (arm ? 0x0100000c : 0x01000007))
      throw new PackagingError('native_binary_architecture');
    if (data.readUInt32LE(12) !== 2) throw new PackagingError('native_binary_type');
    const end = 32 + data.readUInt32LE(20);
    if (end > data.length) throw new PackagingError('native_binary_format');
    let offset = 32;
    for (let index = 0; index < data.readUInt32LE(16); index++) {
      if (offset + 8 > end) throw new PackagingError('native_binary_format');
      const size = data.readUInt32LE(offset + 4);
      if (size < 8 || offset + size > end) throw new PackagingError('native_binary_format');
      offset += size;
    }
    if (offset !== end) throw new PackagingError('native_binary_format');
    return;
  }
  if (data.length < 64 || !data.subarray(0, 7).equals(Buffer.from([0x7f, 0x45, 0x4c, 0x46, 2, 1, 1])))
    throw new PackagingError('native_binary_format');
  if (data.readUInt16LE(18) !== (arm ? 183 : 62)) throw new PackagingError('native_binary_architecture');
  const type = data.readUInt16LE(16);
  if (type !== 2 && type !== 3) throw new PackagingError('native_binary_type');
  const entry = data.readBigUInt64LE(24);
  if (entry === 0n) throw new PackagingError('native_binary_type');
  const offset = data.readBigUInt64LE(32);
  const size = data.readUInt16LE(54);
  const count = data.readUInt16LE(56);
  if (
    data.readUInt32LE(20) !== 1 ||
    data.readUInt16LE(52) !== 64 ||
    size !== 56 ||
    count === 0 ||
    offset < 64n ||
    offset + BigInt(size * count) > BigInt(data.length)
  )
    throw new PackagingError('native_binary_format');
  let executableEntry = false;
  let pie = false;
  for (let index = 0; index < count; index++) {
    const start = Number(offset) + index * size;
    const kind = data.readUInt32LE(start);
    const flags = data.readUInt32LE(start + 4);
    const fileOffset = data.readBigUInt64LE(start + 8);
    const address = data.readBigUInt64LE(start + 16);
    const fileSize = data.readBigUInt64LE(start + 32);
    const memorySize = data.readBigUInt64LE(start + 40);
    if (fileOffset + fileSize > BigInt(data.length)) throw new PackagingError('native_binary_format');
    if (kind === 1 && flags & 1 && entry >= address && entry < address + memorySize) executableEntry = true;
    if (kind === 3 && fileSize > 1n && data[Number(fileOffset + fileSize - 1n)] === 0) pie = true;
    if (kind === 2) {
      for (let position = fileOffset; position + 16n <= fileOffset + fileSize; position += 16n) {
        const tag = data.readBigUInt64LE(Number(position));
        if (tag === 0n) break;
        if (tag === 0x6ffffffbn && data.readBigUInt64LE(Number(position + 8n)) & 0x08000000n) pie = true;
      }
    }
  }
  if (!executableEntry || (type === 3 && !pie)) throw new PackagingError('native_binary_type');
}

async function readRegularFile(path: string, expected?: Stats): Promise<Buffer> {
  const file = await open(path, constants.O_RDONLY | constants.O_NOFOLLOW | constants.O_NONBLOCK).catch(
    (error: unknown) => {
      if (expected && error instanceof Error && 'code' in error && error.code === 'ELOOP')
        throw new PackagingError('file_changed', error);
      throw error;
    },
  );
  try {
    const info = await file.stat();
    if (!info.isFile()) throw new PackagingError('unsupported_filesystem_entry');
    if (expected && (info.dev !== expected.dev || info.ino !== expected.ino)) throw new PackagingError('file_changed');
    return await file.readFile();
  } finally {
    await file.close();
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
        throw new PackagingError('bundle_link_escape');
      links?.push({ path: relative(root, file), target: link });
      continue;
    }
    if (info.isDirectory()) result.push(...(await checksums(file, root, links)));
    else if (info.isFile())
      result.push({ path: relative(root, file), sha256: hash(await readRegularFile(file, info)) });
    else throw new PackagingError('unsupported_filesystem_entry');
  }
  return result;
}

export async function packageAcceptance(
  input: unknown,
  configDirectory: string,
): Promise<{ archive: string; sha256: string }> {
  const config = packageConfigSchema.parse(input);
  if (config.target !== hostTarget) throw new PackagingError('unsupported_target');
  const repository = command(
    'git',
    ['rev-parse', '--show-toplevel'],
    workspaceRoot,
    'source_capture_failed',
  ).stdout.replace(/\r?\n$/, '');
  const output = await outputPath(configDirectory, config.outputDirectory);
  await lstat(output).then(
    () => {
      throw new PackagingError('output_exists');
    },
    (error: unknown) => {
      if (!(error instanceof Error && 'code' in error && error.code === 'ENOENT')) throw error;
    },
  );
  const staging = await mkdtemp(join(tmpdir(), 'board-acceptance-'));
  let publication: string | undefined;
  let reserved = false;
  let published = false;
  try {
    const captured = join(staging, 'source');
    const source = await captureSource(
      repository,
      captured,
      (args) => command('git', args, repository, 'source_capture_failed').stdout,
      readRegularFile,
    );
    const capturedWorkspace = join(captured, 'tsworkspace');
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
    command(
      'pnpm',
      ['--filter', '@trogonai/board-acceptance...', 'install', '--offline', '--frozen-lockfile', '--ignore-scripts'],
      capturedWorkspace,
      'dependency_install_failed',
    );
    command('pnpm', ['--filter', '@trogonai/board-hosting', 'build'], capturedWorkspace, 'build_failed');
    const hosting = join(bundle, 'hosting');
    command(
      'pnpm',
      ['--filter', '@trogonai/board-acceptance', 'deploy', '--prod', '--legacy', hosting],
      capturedWorkspace,
      'deploy_failed',
    );
    await stripPackageManagerMetadata(hosting);
    const execution = command(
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
      'acceptance_failed',
      true,
    );
    const { acceptanceReportSchema } = await import('./acceptance.ts');
    let acceptance: z.infer<typeof acceptanceReportSchema>;
    try {
      acceptance = acceptanceReportSchema.parse(JSON.parse(await readFile(join(bundle, 'acceptance.json'), 'utf8')));
    } catch (error) {
      throw new PackagingError('acceptance_failed', error);
    }
    if (acceptance.source.revision !== source.commit || acceptance.source.dirty !== source.dirty)
      throw new PackagingError('acceptance_failed');
    if (execution.status !== 0 || acceptance.mode !== 'mock' || acceptance.status !== 'passed') {
      const diagnostics = await mkdtemp(join(dirname(output), '.board-package-failed-'));
      await writeFile(join(diagnostics, 'acceptance.json'), JSON.stringify(acceptance, null, 2) + '\n');
      throw new PackagingError('acceptance_failed');
    }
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
    await cp(join(captured, 'docs/how-to/board/package-and-verify.md'), join(bundle, 'DEPLOYMENT.md'));
    for (const document of ['run-for-a-tenant.md', 'protocol-compatibility.md']) {
      await cp(join(captured, 'docs/how-to/board', document), join(bundle, document));
    }
    await mkdir(join(bundle, 'config'));
    for (const name of ['permissions.zed', 'caller-acl.json']) {
      await cp(join(captured, 'rsworkspace/crates/board/board-server', name), join(bundle, 'config', name));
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
    publication = await mkdtemp(join(dirname(output), '.board-package-publish-'));
    await writeFile(join(publication, 'acceptance.json'), JSON.stringify(acceptance, null, 2) + '\n');
    command('tar', ['-czf', join(publication, archive), '-C', staging, 'board'], captured, 'archive_failed');
    const sha256 = hash(await readFile(join(publication, archive)));
    await writeFile(join(publication, `${archive}.sha256`), `${sha256}  ${archive}\n`);
    const result = z.strictObject({ archive: z.string(), sha256: fingerprintSchema }).parse({ archive, sha256 });
    await reserveOutputDirectory(configDirectory, config.outputDirectory);
    reserved = true;
    try {
      await rename(publication, output);
    } catch (error) {
      throw new PackagingError('publish_failed', error);
    }
    published = true;
    return result;
  } finally {
    if (reserved && !published) await rm(output, { recursive: true, force: true });
    if (publication) await rm(publication, { recursive: true, force: true });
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
    process.stderr.write(JSON.stringify(packagingFailure(error)) + '\n');
    process.exitCode = 1;
  }
}
