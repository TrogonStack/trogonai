import assert from 'node:assert/strict';
import childProcess from 'node:child_process';
import { createHash } from 'node:crypto';
import fs from 'node:fs';
import fsPromises from 'node:fs/promises';
import { syncBuiltinESMExports } from 'node:module';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { test, type TestContext } from 'node:test';
import { fileURLToPath } from 'node:url';

import { runAcceptance } from '../scripts/acceptance.ts';
import { packageAcceptance } from '../scripts/package-acceptance.ts';

const revision = 'a'.repeat(40);
const tree = 'b'.repeat(40);
const sourcePath = 'tsworkspace/packages/board-hosting/src/index.ts';
const liveWorkspace = resolve(dirname(fileURLToPath(import.meta.url)), '../../..');
const blob = (value: Buffer) => createHash('sha1').update(`blob ${value.length}\0`).update(value).digest('hex');

async function fixture(context: TestContext, untracked: string[] = [], options: { committedLink?: boolean } = {}) {
  const root = fs.mkdtempSync(join(tmpdir(), 'board-package-api-'));
  const repository = join(root, 'source');
  const configuration = join(root, 'config');
  const files = new Map<string, Buffer>([
    [sourcePath, Buffer.from('captured source')],
    ['tsworkspace/package.json', Buffer.from('{}')],
    ['captured-only.txt', Buffer.from('tracked input')],
    ['tsworkspace/pnpm-workspace.yaml', Buffer.from('packages: []\n')],
    ['docs/how-to/board/package-and-verify.md', Buffer.from('deployment')],
    ['docs/how-to/board/run-for-a-tenant.md', Buffer.from('tenant')],
    ['docs/how-to/board/protocol-compatibility.md', Buffer.from('protocol')],
    ['rsworkspace/crates/board/board-server/permissions.zed', Buffer.from('schema')],
    ['rsworkspace/crates/board/board-server/caller-acl.json', Buffer.from('{}')],
  ]);
  if (options.committedLink) files.set('tracked-link.ts', Buffer.from(sourcePath));
  for (const [path, bytes] of files) {
    fs.mkdirSync(dirname(join(repository, path)), { recursive: true });
    if (path === 'tracked-link.ts') fs.symlinkSync(sourcePath, join(repository, path));
    else {
      fs.writeFileSync(join(repository, path), bytes);
      fs.chmodSync(join(repository, path), 0o644);
    }
  }
  for (const path of untracked) fs.writeFileSync(join(repository, path), 'untracked source');
  fs.mkdirSync(configuration);
  const native = Buffer.alloc(process.platform === 'linux' ? 512 : 32);
  if (process.platform === 'linux') {
    native.set([0x7f, 0x45, 0x4c, 0x46, 2, 1, 1]);
    native.writeUInt16LE(2, 16);
    native.writeUInt16LE(process.arch === 'arm64' ? 183 : 62, 18);
    native.writeUInt32LE(1, 20);
    native.writeBigUInt64LE(0x400100n, 24);
    native.writeBigUInt64LE(64n, 32);
    native.writeUInt16LE(64, 52);
    native.writeUInt16LE(56, 54);
    native.writeUInt16LE(1, 56);
    native.writeUInt32LE(1, 64);
    native.writeUInt32LE(5, 68);
    native.writeBigUInt64LE(0x400000n, 80);
    native.writeBigUInt64LE(512n, 96);
    native.writeBigUInt64LE(512n, 104);
  } else {
    native.writeUInt32LE(0xfeedfacf);
    native.writeUInt32LE(process.arch === 'arm64' ? 0x0100000c : 0x01000007, 4);
    native.writeUInt32LE(2, 12);
  }
  fs.writeFileSync(join(configuration, 'server'), native);
  const sample = await runAcceptance({ source: { revision, dirty: false } });
  const state = {
    failAcceptance: false,
    failArchive: false,
    changeAndRestore: false,
    redirectSourceParent: false,
    builtSource: '',
    builtMode: 0,
    capturedLinks: [] as { path: string; target: string }[],
    publishedSource: undefined as unknown,
    commands: [] as string[][],
  };
  const write = (path: string, bytes: string | Buffer) => {
    fs.mkdirSync(dirname(path), { recursive: true });
    fs.writeFileSync(path, bytes);
  };
  const mock = context.mock.method(
    childProcess,
    'spawnSync',
    (program: string, args: string[], options: { cwd: string }) => {
      let stdout = '';
      state.commands.push([program, ...args]);
      if (program === 'git') {
        if (args[0] === 'rev-parse')
          stdout = (args[1] === '--show-toplevel' ? repository : args[1] === 'HEAD' ? revision : tree) + '\n';
        else if (args[0] === 'diff') stdout = '';
        else if (args[0] === 'ls-tree')
          stdout = [...files]
            .map(
              ([path, bytes]) => `${path === 'tracked-link.ts' ? '120000' : '100644'} blob ${blob(bytes)}\t${path}\0`,
            )
            .join('');
        else if (args[0] === 'ls-files') {
          stdout = [...(args.includes('--cached') ? files.keys() : []), ...untracked]
            .sort()
            .map((path) => path + '\0')
            .join('');
          if (state.redirectSourceParent) {
            const parent = dirname(join(repository, sourcePath));
            const external = join(root, 'external-source');
            fs.mkdirSync(external);
            fs.writeFileSync(join(external, 'index.ts'), 'outside source');
            fs.renameSync(parent, join(root, 'retained-source'));
            fs.symlinkSync(external, parent);
            state.redirectSourceParent = false;
          }
        } else throw new Error('Unexpected fixture Git operation');
      } else if (program === 'pnpm') {
        if (args.includes('build')) {
          const live = join(repository, sourcePath);
          const original = fs.readFileSync(live);
          if (state.changeAndRestore) fs.writeFileSync(live, 'intervening live edit');
          const buildInput =
            options.cwd === liveWorkspace ? live : join(options.cwd, 'packages/board-hosting/src/index.ts');
          try {
            state.builtSource = fs.readFileSync(buildInput, 'utf8');
            state.builtMode = fs.statSync(buildInput).mode & 0o7777;
            const buildRoot = options.cwd === liveWorkspace ? repository : dirname(options.cwd);
            state.capturedLinks = [...files.keys(), ...untracked]
              .filter(
                (path) => fs.existsSync(join(buildRoot, path)) && fs.lstatSync(join(buildRoot, path)).isSymbolicLink(),
              )
              .map((path) => ({ path, target: fs.readlinkSync(join(buildRoot, path)) }));
          } finally {
            fs.writeFileSync(live, original);
          }
        } else if (args.includes('deploy')) {
          const hosting = args.at(-1)!;
          fs.mkdirSync(join(hosting, 'node_modules'), { recursive: true });
          write(join(hosting, 'dist/index.js'), state.builtSource);
        } else if (!args.includes('install')) throw new Error('Unexpected fixture pnpm operation');
      } else if (program === process.execPath) {
        const report = structuredClone(sample);
        report.source = {
          revision: args[args.indexOf('--source-revision') + 1],
          dirty: args[args.indexOf('--source-dirty') + 1] === 'true',
        };
        if (state.failAcceptance) {
          report.status = 'failed';
          report.scenarios[0].status = 'failed';
          report.scenarios[0].failure = 'injected_failure';
        }
        write(join(options.cwd, '../acceptance.json'), JSON.stringify(report));
      } else if (program === 'tar') {
        const bundle = join(args[args.indexOf('-C') + 1], 'board');
        state.publishedSource = JSON.parse(fs.readFileSync(join(bundle, 'provenance.json'), 'utf8')).source;
        write(args[args.indexOf('-czf') + 1], 'complete archive fixture');
        if (state.failArchive)
          return { pid: 0, output: [null, '', ''], stdout: '', stderr: '', status: 1, signal: null };
      } else throw new Error('Unexpected fixture command');
      return { pid: 0, output: [null, stdout, ''], stdout, stderr: '', status: 0, signal: null };
    },
  );
  syncBuiltinESMExports();
  context.after(() => {
    mock.mock.restore();
    syncBuiltinESMExports();
    fs.rmSync(root, { recursive: true, force: true });
  });
  return {
    state,
    repository,
    configuration,
    output: join(configuration, 'bundle'),
    run: (outputDirectory = 'bundle') =>
      packageAcceptance({ schemaVersion: 1, binaries: { server: 'server' }, outputDirectory }, configuration),
  };
}

test('packaging preserves the first untracked Git path including its leading space', async (context) => {
  const api = await fixture(context, [' draft.ts', 'tab\tand\nnewline.ts ']);
  await api.run();
});

test('packaging builds captured source when a live edit is restored before completion', async (context) => {
  const api = await fixture(context);
  api.state.changeAndRestore = true;
  await api.run();
  assert.equal(api.state.builtSource, 'captured source');
  assert.equal((api.state.publishedSource as { dirty: boolean }).dirty, false);
});

test('source capture refuses an ancestor redirected outside after Git enumerates names', async (context) => {
  const api = await fixture(context);
  api.state.redirectSourceParent = true;
  await assert.rejects(api.run(), { code: 'source_link_escape' });
  assert.equal(fs.existsSync(api.output), false);
});

test('committed symlink permission differences do not invent dirty source changes', async (context) => {
  const api = await fixture(context, [], { committedLink: true });
  const original = fsPromises.lstat;
  const metadata = context.mock.method(fsPromises, 'lstat', async (...args: Parameters<typeof original>) => {
    const info = await original(...args);
    if (args[0] === join(api.repository, 'tracked-link.ts') && typeof info.mode === 'number')
      info.mode = (info.mode & ~0o777) | 0o755;
    return info;
  });
  syncBuiltinESMExports();
  try {
    await api.run();
    assert.equal((api.state.publishedSource as { dirty: boolean }).dirty, false);
    assert.deepEqual(api.state.capturedLinks, [{ path: 'tracked-link.ts', target: sourcePath }]);
  } finally {
    metadata.mock.restore();
    syncBuiltinESMExports();
  }
});

test('failed acceptance leaves the final destination unused and permits the same configuration to retry', async (context) => {
  const api = await fixture(context);
  api.state.failAcceptance = true;
  await assert.rejects(api.run(), { code: 'acceptance_failed' });
  assert.equal(fs.existsSync(api.output), false);
  const diagnostics = fs.readdirSync(api.configuration).filter((name) => name.startsWith('.board-package-failed-'));
  assert.equal(diagnostics.length, 1);
  assert.equal(
    JSON.parse(fs.readFileSync(join(api.configuration, diagnostics[0], 'acceptance.json'), 'utf8')).status,
    'failed',
  );
  api.state.failAcceptance = false;
  await api.run();
});

test('archive failure cleans partial publication and permits a retry', async (context) => {
  const api = await fixture(context);
  api.state.failArchive = true;
  await assert.rejects(api.run(), { code: 'archive_failed' });
  assert.equal(fs.existsSync(api.output), false);
  api.state.failArchive = false;
  await api.run();
});

test('captured dirty bytes, executable modes, deletions and link text determine provenance', async (context) => {
  const api = await fixture(context, ['alias.ts']);
  const path = join(api.repository, sourcePath);
  fs.writeFileSync(path, 'dirty captured source');
  fs.chmodSync(path, 0o755);
  fs.rmSync(join(api.repository, 'captured-only.txt'));
  fs.rmSync(join(api.repository, 'alias.ts'));
  fs.symlinkSync(sourcePath, join(api.repository, 'alias.ts'));
  await api.run('first');
  const first = api.state.publishedSource as { dirty: boolean; changesSha256: string };
  assert.equal(first.dirty, true);
  assert.equal(api.state.builtSource, 'dirty captured source');
  assert.equal(api.state.builtMode, 0o755);
  assert.deepEqual(api.state.capturedLinks, [{ path: 'alias.ts', target: sourcePath }]);
  fs.chmodSync(path, 0o644);
  await api.run('second');
  assert.notEqual((api.state.publishedSource as { changesSha256: string }).changesSha256, first.changesSha256);
});

test('a preexisting destination is preserved before any build command runs', async (context) => {
  const api = await fixture(context);
  fs.mkdirSync(api.output);
  fs.writeFileSync(join(api.output, 'retained'), 'operator file');
  await assert.rejects(api.run(), { code: 'output_exists' });
  assert.equal(fs.readFileSync(join(api.output, 'retained'), 'utf8'), 'operator file');
  assert.equal(
    api.state.commands.some(([program]) => program === 'pnpm'),
    false,
  );
});

test('a failed publication removes only its reservation and permits retry', async (context) => {
  const api = await fixture(context);
  const rename = context.mock.method(fsPromises, 'rename', async () => {
    throw Object.assign(new Error('injected failure'), { code: 'EIO' });
  });
  syncBuiltinESMExports();
  await assert.rejects(api.run(), { code: 'publish_failed' });
  assert.equal(fs.existsSync(api.output), false);
  rename.mock.restore();
  syncBuiltinESMExports();
  await api.run();
});

test('packaging CLI emits a typed sanitized configuration diagnostic', () => {
  const root = fs.mkdtempSync(join(tmpdir(), 'board-package-cli-'));
  try {
    const configuration = join(root, 'input.json');
    const marker = 'fixture-value-that-must-not-appear';
    fs.writeFileSync(configuration, JSON.stringify({ schemaVersion: 2, unexpected: marker }));
    const result = childProcess.spawnSync(
      process.execPath,
      [fileURLToPath(new URL('../scripts/package-acceptance.ts', import.meta.url)), '--config', configuration],
      { encoding: 'utf8' },
    );
    assert.equal(result.status, 1);
    assert.equal(result.stdout, '');
    const report = JSON.parse(result.stderr);
    assert.equal(report.status, 'failed');
    assert.equal(report.stage, 'configuration');
    assert.equal(report.code, 'invalid_configuration');
    assert.equal(result.stderr.includes(marker), false);
    assert.equal(result.stderr.includes(configuration), false);
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});
