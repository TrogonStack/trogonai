import { spawn, spawnSync } from 'node:child_process';
import { once } from 'node:events';
import { mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

import { describe, expect, it } from 'vitest';

const helperUrl = new URL('../acceptance/darwin-guest-commands.mjs', import.meta.url).href;
const input = 'Hello, World!\n';
const expected = 'Goodbye, World!\n';
async function helper() {
  return import(/* @vite-ignore */ helperUrl);
}

function runGuest(command: string, args: string[], cwd: string) {
  return spawnSync(command, args, {
    cwd,
    encoding: 'utf8',
    env: { PATH: cwd, HOME: cwd },
    timeout: 3000,
  });
}

describe.skipIf(process.platform === 'win32')('Darwin worker guest commands', () => {
  it('keeps native Darwin transform, print, remove and wait commands', async () => {
    const { darwinWorkerCommands } = await helper();
    const commands = darwinWorkerCommands({ SANDBOX_DARWIN_MODE: 'native' });
    const root = await mkdtemp(join(tmpdir(), 'darwin-native-cmd-'));
    try {
      const source = join(root, 'in');
      const artifact = join(root, 'out');
      await writeFile(source, input);
      const transformed = spawnSync('/bin/sh', ['-c', commands.transform, 'sh', source, artifact], {
        encoding: 'utf8',
      });
      expect(transformed.status).toBe(7);
      expect(transformed.stdout).toBe(expected);
      expect(transformed.stderr).toBe('diagnostic');
      expect(await readFile(artifact, 'utf8')).toBe(expected);
      const printed = spawnSync(commands.printFile.cmd, [...commands.printFile.args, artifact], {
        encoding: 'utf8',
      });
      expect(printed.status).toBe(0);
      expect(printed.stdout).toBe(expected);
      const removed = spawnSync(commands.remove.cmd, [...commands.remove.args, source, artifact], {
        encoding: 'utf8',
      });
      expect(removed.status).toBe(0);
      expect(commands.wait).toEqual({
        cmd: '/bin/sh',
        args: ['-c', 'exec sleep 300'],
        detached: true,
      });
    } finally {
      await rm(root, { recursive: true, force: true });
    }
  });

  it('runs Wasm worker commands on a guest that has bash and no cat, rm, sed or sleep', async () => {
    const { darwinWorkerCommands } = await helper();
    const commands = darwinWorkerCommands({ SANDBOX_DARWIN_MODE: 'wasm' });
    const root = await mkdtemp(join(tmpdir(), 'darwin-wasm-cmd-'));
    try {
      const source = join(root, 'in');
      const artifact = join(root, 'out');
      await writeFile(source, input);
      const transformed = runGuest('/bin/sh', ['-c', commands.transform, 'sh', source, artifact], root);
      expect(transformed.status, transformed.stderr).toBe(7);
      expect(transformed.stdout).toBe(expected);
      expect(transformed.stderr).toBe('diagnostic');
      expect(await readFile(artifact, 'utf8')).toBe(expected);
      expect(commands.printFile.cmd).toBe('/bin/sh');
      const printed = runGuest(commands.printFile.cmd, [...commands.printFile.args, artifact], root);
      expect(printed.status, printed.stderr).toBe(0);
      expect(printed.stdout).toBe(expected);
      expect(commands.remove.kind).toBe('structured');
      expect(commands.wait.cmd).toBe('/bin/sh');
      expect(commands.wait.stdin).toBe('interactive');
      expect(commands.wait.args[0]).toBe('-c');
      const waiting = spawn(commands.wait.cmd, ['-c', `printf 'ready\\n'; ${commands.wait.args[1]}`], {
        cwd: root,
        env: { PATH: root, HOME: root },
        timeout: 3000,
      });
      const exited = once(waiting, 'exit');
      try {
        const [ready] = await Promise.race([once(waiting.stdout, 'data'), exited]);
        expect(String(ready)).toBe('ready\n');
        expect(waiting.kill('SIGTERM')).toBe(true);
        const [, signal] = await exited;
        expect(signal).toBe('SIGTERM');
      } finally {
        waiting.stdin.destroy();
      }
    } finally {
      await rm(root, { recursive: true, force: true });
    }
  });
});
