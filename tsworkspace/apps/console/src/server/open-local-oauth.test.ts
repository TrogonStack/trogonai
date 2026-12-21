import { spawnSync } from 'node:child_process';
import {
  chmodSync,
  existsSync,
  lstatSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  realpathSync,
  rmSync,
  symlinkSync,
  writeFileSync,
} from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

import { expect, it, onTestFinished } from 'vitest';

import { nodeLauncherEnv } from '../test/node-launcher-env.ts';

function fixture() {
  const dir = realpathSync(mkdtempSync(join(tmpdir(), 'console-launcher-')));
  onTestFinished(() => rmSync(dir, { recursive: true, force: true }));
  const home = join(dir, 'private home');
  mkdirSync(home, { mode: 0o700 });
  const launcher = join(dir, 'launcher.sh');
  const source = readFileSync(join(import.meta.dirname, 'open-local-oauth.sh'), 'utf8');
  const copy = source.replace(/^chrome=.*$/m, 'chrome="$TMPDIR/chrome"');
  expect(copy).not.toContain('/Applications/Google Chrome.app');
  writeFileSync(launcher, copy);
  const stub = (name: string, body: string) =>
    writeFileSync(join(dir, name), '#!/bin/sh\nset -eu\n' + body, { mode: 0o700 });
  stub('mkcert', 'echo "$TMPDIR"');
  // Stub the TLS preflight only. Run the actual profile checks against a synthetic home.
  stub(
    'node',
    `if [ "$#" -eq 2 ]; then exec "$NODE_BINARY" "$@"; fi
    test "$3" = "https://localhost:$EXPECTED_PORT/provider-settings?view=personal"
    test "$5" = "$SERVED_MODE"
    echo test-pin`,
  );
  stub(
    'chrome',
    `profile=\${1#--user-data-dir=}
    test -d "$profile"
    test "$4" = '--ignore-certificate-errors-spki-list=test-pin'
    echo "$profile" > "$TMPDIR/profile"
    if [ -n "$EDIT" ]; then echo ')' >> "$TMPDIR/launcher.sh"; fi
    exit "$STATUS"`,
  );
  const run = (mode: string, overrides: Record<string, string> = {}) =>
    spawnSync('/bin/sh', [launcher, mode], {
      cwd: join(import.meta.dirname, '../..'),
      encoding: 'utf8',
      env: {
        ...nodeLauncherEnv,
        PATH: dir + ':/bin:/usr/bin',
        HOME: home,
        TMPDIR: dir,
        NODE_BINARY: process.env.JS_BINARY__NODE_BINARY ?? process.execPath,
        SERVED_MODE: mode,
        EXPECTED_PORT: mode === 'local' ? '8444' : '8443',
        STATUS: '0',
        EDIT: '',
        ...overrides,
      },
    });
  const root = join(home, '.local', 'share', 'trogonai', 'console');
  const profile = () => readFileSync(join(dir, 'profile'), 'utf8').trim();
  return { dir, home, launcher, copy, run, root, profile };
}

it.each([0, 17])('ignores edits while Chrome runs and preserves exit status %i', (status) => {
  const { run, launcher, copy, profile, root } = fixture();
  const result = run('relay', { EDIT: 'yes', STATUS: String(status) });
  expect(readFileSync(launcher, 'utf8')).toBe(copy + ')\n');
  expect(existsSync(profile())).toBe(false);
  expect(existsSync(root)).toBe(false);
  expect(result.stderr).toBe('');
  expect(result.status).toBe(status);
});

it('preserves a private local profile through exits and keeps relay disposable', () => {
  const { run, profile, root } = fixture();
  expect(run('local').status).toBe(0);
  const local = profile();
  expect(local).toBe(join(root, '.chrome-local-trogonai.local'));
  for (const path of [root, local]) {
    const stat = lstatSync(path);
    expect(stat.isDirectory()).toBe(true);
    expect(stat.mode & 0o777).toBe(0o700);
    expect(stat.uid).toBe(process.getuid?.());
  }
  const marker = join(local, 'marker');
  writeFileSync(marker, 'test');
  expect(run('relay').status).toBe(0);
  expect(profile()).not.toBe(local);
  expect(existsSync(profile())).toBe(false);
  expect(run('local', { STATUS: '17' }).status).toBe(17);
  expect(profile()).toBe(local);
  expect(readFileSync(marker, 'utf8')).toBe('test');
});

it('separates local profiles by deployment', () => {
  const { dir, run, profile, root } = fixture();
  const config = join(dir, 'console.toml');
  writeFileSync(
    config,
    '[deployment]\norganization="example"\nenvironment="test"\n[oauth.application]\ndisplay_name="Example"\n',
  );
  expect(run('local', { TROGONAI_CONSOLE_CONFIG_FILE: config }).status).toBe(0);
  expect(profile()).toBe(join(root, '.chrome-local-example.test'));
});

it('uses a configured Compose port only for the local Console', () => {
  const { run } = fixture();
  const port = { TROGONAI_LOCAL_CONSOLE_PORT: '8555' };
  expect(run('local', { ...port, EXPECTED_PORT: '8555' }).status).toBe(0);
  expect(run('relay', port).status).toBe(0);
});

it.each(['profile symlink', 'ancestor symlink', 'public profile', 'public root', 'writable ancestor', 'file'])(
  'refuses an unsafe local profile path with a %s',
  (kind) => {
    const { dir, run, root, home } = fixture();
    const local = join(root, '.chrome-local-trogonai.local');
    const adjacent = join(dir, 'other');
    mkdirSync(adjacent, { mode: 0o700 });
    if (kind === 'ancestor symlink') {
      symlinkSync(adjacent, join(home, '.local'));
    } else {
      mkdirSync(root, { recursive: true, mode: 0o700 });
      if (kind === 'profile symlink') symlinkSync(adjacent, local);
      if (kind === 'public root') chmodSync(root, 0o755);
      if (kind === 'writable ancestor') chmodSync(join(home, '.local'), 0o775);
      if (kind === 'public profile') {
        mkdirSync(local);
        chmodSync(local, 0o755);
      }
      if (kind === 'file') writeFileSync(local, 'test');
    }
    expect(run('local').status).toBe(1);
    expect(existsSync(join(dir, 'profile'))).toBe(false);
    expect(existsSync(join(adjacent, 'share'))).toBe(false);
  },
);

it.each(['local', 'relay', 'invalid'])('does not open a browser for an unverified %s mode', (mode) => {
  const { dir, run, root } = fixture();
  expect(run(mode, { SERVED_MODE: mode === 'local' ? 'relay' : 'local' }).status).toBe(1);
  expect(existsSync(root)).toBe(false);
  expect(existsSync(join(dir, 'profile'))).toBe(false);
});
