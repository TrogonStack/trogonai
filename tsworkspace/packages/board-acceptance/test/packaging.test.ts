import assert from 'node:assert/strict';
import fs from 'node:fs';
import { mkdir, mkdtemp, readFile, realpath, rename, rm, symlink, writeFile } from 'node:fs/promises';
import { syncBuiltinESMExports } from 'node:module';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';

import {
  packageConfigSchema,
  checksums,
  reserveOutputDirectory,
  stripPackageManagerMetadata,
  validateNativeBinary,
} from '../scripts/package-acceptance.ts';

const config = {
  schemaVersion: 1,
  target: 'aarch64-apple-darwin',
  binaries: { server: 'board-server' },
  outputDirectory: 'bundle',
};

test('packaging configuration excludes credentials and rejects undocumented fields', () => {
  assert.equal(packageConfigSchema.parse(config).target, 'aarch64-apple-darwin');
  assert.equal(packageConfigSchema.safeParse({ ...config, token: 'placeholder' }).success, false);
  assert.equal(packageConfigSchema.safeParse({ ...config, binaries: { server: '' } }).success, false);
  assert.equal(packageConfigSchema.safeParse({ ...config, outputDirectory: '../escape' }).success, false);
  assert.equal(packageConfigSchema.safeParse({ ...config, outputDirectory: '/absolute' }).success, false);
  assert.equal(packageConfigSchema.safeParse({ ...config, outputDirectory: 'nested/../../escape' }).success, false);
  assert.equal(
    packageConfigSchema.safeParse({
      ...config,
      ciObservation: {
        url: 'https://credential:placeholder@github.com/team/repo/actions/runs/1',
        commit: '0'.repeat(40),
        status: 'passed',
        observedAt: '2026-12-03T12:00:00Z',
      },
    }).success,
    false,
  );
  assert.equal(
    packageConfigSchema.safeParse({ ...config, ciObservation: { url: 'https://example.com', status: 'passed' } })
      .success,
    false,
  );
});

test('packaging checks ELF architecture instead of relabeling a native binary', () => {
  const elf = Buffer.alloc(64);
  elf.set([0x7f, 0x45, 0x4c, 0x46, 2, 1]);
  elf.writeUInt16LE(183, 18);
  validateNativeBinary(elf, 'aarch64-unknown-linux-gnu');
  assert.throws(() => validateNativeBinary(elf, 'x86_64-unknown-linux-gnu'), /does not match/);
  assert.throws(() => validateNativeBinary(elf, 'aarch64-apple-darwin'), /does not match/);
});

test('packaging checks Mach-O architecture and rejects scripts and truncated data', () => {
  const macho = Buffer.alloc(32);
  macho.writeUInt32LE(0xfeedfacf, 0);
  macho.writeUInt32LE(0x0100000c, 4);
  validateNativeBinary(macho, 'aarch64-apple-darwin');
  assert.throws(() => validateNativeBinary(macho, 'x86_64-apple-darwin'), /does not match/);
  assert.throws(() => validateNativeBinary(Buffer.from('#!/bin/sh\n'), 'aarch64-apple-darwin'), /does not match/);
  assert.throws(() => validateNativeBinary(Buffer.alloc(3), 'aarch64-apple-darwin'), /does not match/);
});

test('packaging refuses a file replaced by an outside symlink after inspection', async (context) => {
  const root = await mkdtemp(join(tmpdir(), 'board-package-race-'));
  const bundle = join(root, 'bundle');
  const file = join(bundle, 'entry');
  const outside = join(root, 'outside');
  const original = fs.promises.lstat;
  try {
    await mkdir(bundle);
    await writeFile(file, 'bundled bytes');
    await writeFile(outside, 'outside bytes');
    context.mock.method(fs.promises, 'lstat', async (...args: Parameters<typeof original>) => {
      const info = await original(...args);
      if (args[0] === file) {
        await rename(file, join(root, 'original'));
        await symlink(outside, file);
      }
      return info;
    });
    syncBuiltinESMExports();
    await assert.rejects(checksums(bundle));
  } finally {
    context.mock.restoreAll();
    syncBuiltinESMExports();
    await rm(root, { recursive: true, force: true });
  }
});

test('packaging refuses a regular file replaced after inspection', async (context) => {
  const root = await mkdtemp(join(tmpdir(), 'board-package-replaced-file-'));
  const file = join(root, 'entry');
  const original = fs.promises.lstat;
  try {
    await writeFile(file, 'original bytes');
    context.mock.method(fs.promises, 'lstat', async (...args: Parameters<typeof original>) => {
      const info = await original(...args);
      if (args[0] === file) {
        await rename(file, join(root, 'original'));
        await writeFile(file, 'replacement bytes');
      }
      return info;
    });
    syncBuiltinESMExports();
    await assert.rejects(checksums(root), /changed during inspection/);
  } finally {
    context.mock.restoreAll();
    syncBuiltinESMExports();
    await rm(root, { recursive: true, force: true });
  }
});

test('packaging refuses a parent replaced with a symlink after file inspection', async (context) => {
  const root = await mkdtemp(join(tmpdir(), 'board-package-parent-race-'));
  const bundle = join(root, 'bundle');
  const parent = join(bundle, 'nested');
  const file = join(parent, 'entry');
  const outside = join(root, 'outside');
  const original = fs.promises.lstat;
  try {
    await mkdir(parent, { recursive: true });
    await mkdir(outside);
    await writeFile(file, 'bundled bytes');
    await writeFile(join(outside, 'entry'), 'outside bytes');
    context.mock.method(fs.promises, 'lstat', async (...args: Parameters<typeof original>) => {
      const info = await original(...args);
      if (args[0] === file) {
        await rename(parent, join(root, 'original'));
        await symlink(outside, parent);
      }
      return info;
    });
    syncBuiltinESMExports();
    await assert.rejects(checksums(bundle), /changed during inspection/);
  } finally {
    context.mock.restoreAll();
    syncBuiltinESMExports();
    await rm(root, { recursive: true, force: true });
  }
});

test('packaging records contained symlink text separately from regular file checksums', async () => {
  const root = await mkdtemp(join(tmpdir(), 'board-package-contained-link-'));
  try {
    await writeFile(join(root, 'entry'), 'bundled bytes');
    await symlink('entry', join(root, 'link'));
    const links: { path: string; target: string }[] = [];
    const files = await checksums(root, root, links);
    assert.deepEqual(
      files.map(({ path }) => path),
      ['entry'],
    );
    assert.deepEqual(links, [{ path: 'link', target: 'entry' }]);
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

test('packaging preserves existing output and rejects parent symlink escapes', async () => {
  const root = await mkdtemp(join(tmpdir(), 'board-package-test-'));
  try {
    await mkdir(join(root, 'existing'));
    await writeFile(join(root, 'existing', 'keep'), 'preserved');
    await assert.rejects(reserveOutputDirectory(root, 'existing'));
    assert.equal(await readFile(join(root, 'existing', 'keep'), 'utf8'), 'preserved');
    await symlink(tmpdir(), join(root, 'escape'));
    await assert.rejects(reserveOutputDirectory(root, 'escape/new-bundle'), /symlink/);
    await assert.rejects(reserveOutputDirectory(root, '../new-bundle'));
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

test('packaging removes generated store metadata and command shims while preserving dependency files', async () => {
  const root = await mkdtemp(join(tmpdir(), 'board-package-metadata-'));
  try {
    const dependency = join(root, 'node_modules', '.pnpm', 'example', 'node_modules', 'example');
    await mkdir(join(dependency, 'node_modules', '.bin'), { recursive: true });
    await writeFile(join(root, 'node_modules', '.modules.yaml'), 'storeDir: machine-specific-store');
    await writeFile(join(root, 'node_modules', '.pnpm', 'lock.yaml'), 'workspace metadata');
    await writeFile(join(dependency, 'node_modules', '.bin', 'generated'), 'machine-specific wrapper');
    await writeFile(join(dependency, 'index.js'), 'export const value = 1;');
    await stripPackageManagerMetadata(root);
    await assert.rejects(readFile(join(root, 'node_modules', '.modules.yaml')));
    await assert.rejects(readFile(join(root, 'node_modules', '.pnpm', 'lock.yaml')));
    await assert.rejects(readFile(join(dependency, 'node_modules', '.bin', 'generated')));
    assert.equal(await readFile(join(dependency, 'index.js'), 'utf8'), 'export const value = 1;');
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

test('packaging remaps the generated first-party self-link into the deployed root', async () => {
  const root = await mkdtemp(join(tmpdir(), 'board-package-self-link-'));
  try {
    const scope = join(root, 'node_modules', '.pnpm', 'node_modules', '@trogonai');
    await mkdir(scope, { recursive: true });
    const self = join(scope, 'board-acceptance');
    await symlink(tmpdir(), self);
    await assert.rejects(checksums(root), /symlink outside/);
    await stripPackageManagerMetadata(root);
    await checksums(root);
    assert.equal((await realpath(self)) === (await realpath(root)), true);
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});
