import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import { pathToFileURL } from 'node:url';

import { launcherDiagnosticSchema, runAcceptanceCommand, sourceMetadata } from '../scripts/run-acceptance.ts';

test('launcher diagnostics identify their stage without exposing error messages or paths', async () => {
  const root = await mkdtemp(join(tmpdir(), 'board-launcher-test-'));
  try {
    const directory = join(root, 'acceptance');
    await mkdir(directory);
    let stdout = '';
    let stderr = '';
    const io = {
      stdout: (value: string) => {
        stdout += value;
      },
      stderr: (value: string) => {
        stderr += value;
      },
    };
    const failure = async (args: string[], stage: string, execute?: Parameters<typeof runAcceptanceCommand>[3]) => {
      stdout = '';
      stderr = '';
      assert.equal(await runAcceptanceCommand(args, directory, io, execute), 1);
      assert.equal(stdout, '');
      const diagnostic = launcherDiagnosticSchema.parse(JSON.parse(stderr));
      assert.equal(diagnostic.stage, stage);
      assert.equal(stderr.includes(root), false);
      return diagnostic;
    };
    assert.equal((await failure(['--source', '--bundle'], 'arguments')).code, 'invalid_arguments');
    assert.equal((await failure(['--bundle'], 'metadata')).code, 'metadata_failed');
    await writeFile(
      join(root, 'provenance.json'),
      JSON.stringify({ source: { commit: 'a'.repeat(40), dirty: false } }),
    );
    assert.equal(
      (
        await failure(['--bundle'], 'execution', async () => {
          throw new Error(`report_write_failed: ${root}`);
        })
      ).code,
      'execution_failed',
    );
    assert.equal(
      (await failure(['--bundle', '--report', join(root, 'missing', 'report.json')], 'report')).code,
      'report_write_failed',
    );
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

test('bundle metadata remains usable when Node denies all child processes', async () => {
  const root = await mkdtemp(join(tmpdir(), 'board-permission-provenance-test-'));
  try {
    const directory = join(root, 'acceptance');
    await mkdir(directory);
    await writeFile(join(directory, 'tsconfig.json'), '{}');
    await writeFile(join(root, 'provenance.json'), JSON.stringify({ source: { commit: 'b'.repeat(40), dirty: true } }));
    const launcher = pathToFileURL(join(import.meta.dirname, '../scripts/run-acceptance.ts')).href;
    const program = `import { sourceMetadata } from ${JSON.stringify(launcher)}; process.stdout.write(JSON.stringify(await sourceMetadata(${JSON.stringify(directory)})));`;
    const output = execFileSync(
      process.execPath,
      ['--permission', '--allow-fs-read=*', '--input-type=module', '--eval', program],
      { encoding: 'utf8' },
    );
    assert.deepEqual(JSON.parse(output), { source: { revision: 'b'.repeat(40), dirty: true } });
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

test('a tracked source launcher refuses stale bundle metadata when its Git head is unavailable', async () => {
  const root = await mkdtemp(join(tmpdir(), 'board-source-provenance-test-'));
  try {
    const repository = join(root, 'source');
    const directory = join(repository, 'packages', 'acceptance');
    await mkdir(join(directory, 'scripts'), { recursive: true });
    execFileSync('git', ['init', '--quiet', repository]);
    await writeFile(join(directory, 'package.json'), '{}');
    await writeFile(join(directory, 'tsconfig.json'), '{}');
    await writeFile(join(directory, 'scripts', 'run-acceptance.ts'), 'export {};\n');
    execFileSync('git', ['-C', directory, 'add', 'package.json', 'tsconfig.json', 'scripts/run-acceptance.ts']);
    await writeFile(
      join(repository, 'packages', 'provenance.json'),
      JSON.stringify({ source: { commit: 'a'.repeat(40), dirty: false } }),
    );
    await assert.rejects(sourceMetadata(directory));
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

test('extracted acceptance preserves the bundle source metadata without requiring a checkout', async () => {
  const root = await mkdtemp(join(tmpdir(), 'board-provenance-test-'));
  try {
    await mkdir(join(root, 'hosting'));
    await writeFile(
      join(root, 'provenance.json'),
      JSON.stringify({ source: { commit: 'a'.repeat(40), dirty: true }, binarySourceLink: 'unverified' }),
    );
    assert.deepEqual(await sourceMetadata(join(root, 'hosting')), {
      source: { revision: 'a'.repeat(40), dirty: true },
    });
    await writeFile(join(root, 'provenance.json'), JSON.stringify({ source: { commit: 'invalid', dirty: true } }));
    await assert.rejects(sourceMetadata(join(root, 'hosting')));
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});
