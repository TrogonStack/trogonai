import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { spawnSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';
import { test } from 'node:test';

const root = fileURLToPath(new URL('../../', import.meta.url));
const task = path.join(root, '.config/mise/tasks/github/workflows/release-sandbox-dev/build-release-binaries');
const separator = '\x1f';

function fixture(t) {
  const directory = fs.mkdtempSync(path.join(os.tmpdir(), 'release-build-'));
  t.after(() => fs.rmSync(directory, { recursive: true, force: true }));
  const checkout = path.join(directory, 'checkout with spaces');
  const cargo = path.join(directory, 'cargo alias');
  const rustup = path.join(directory, 'rustup alias');
  const sysroot = path.join(directory, 'toolchain alias');
  for (const name of ['cargo', 'rustup', 'toolchain']) {
    const physical = path.join(directory, `${name} physical`);
    fs.mkdirSync(physical);
    fs.symlinkSync(physical, path.join(directory, `${name} alias`));
  }
  fs.mkdirSync(path.join(checkout, 'rsworkspace'), { recursive: true });
  fs.writeFileSync(path.join(checkout, 'rsworkspace/probe.c'), 'const char *source = __FILE__;\n');
  const bin = path.join(directory, 'bin');
  fs.mkdirSync(bin);
  fs.writeFileSync(path.join(bin, 'rustc'), `#!${process.execPath}\n`
    + "if (process.argv.slice(2).join(' ') !== '--print sysroot') process.exit(2);\n"
    + `process.stdout.write(${JSON.stringify(sysroot)} + '\\n');\n`);
  fs.writeFileSync(path.join(bin, 'cargo'), `#!${process.execPath}\n`
    + "const fs = require('node:fs'); const { spawnSync } = require('node:child_process');\n"
    + "const keys = ['RUSTFLAGS', 'CARGO_ENCODED_RUSTFLAGS', 'CFLAGS', 'CXXFLAGS', 'HOST_CFLAGS', 'TARGET_CFLAGS', 'CFLAGS_aarch64_apple_darwin', 'CC_SHELL_ESCAPED_FLAGS', 'CARGO_TARGET_DIR'];\n"
    + "const flags = Object.fromEntries(keys.map(k => [k, process.env[k] ?? null]));\n"
    + "const response = flags.CFLAGS?.match(/(?:^|\\s)@(\\S+)$/)?.[1];\n"
    + "const record = { argv: process.argv.slice(2), flags, response: response ? { path: response, mode: fs.statSync(response).mode & 0o777, contents: fs.readFileSync(response, 'utf8') } : null };\n"
    + "if (process.env.PROBE_NATIVE === '1') record.native = spawnSync('cc', [...(flags.CFLAGS ?? '').split(/[ \\t\\r\\n\\v\\f]+/).filter(Boolean), '-E', '-P', '-x', 'c', process.env.PROBE_SOURCE], { encoding: 'utf8' });\n"
    + "fs.writeFileSync(process.env.RECORDING_FILE, JSON.stringify(record));\n");
  for (const name of ['cargo', 'rustc']) fs.chmodSync(path.join(bin, name), 0o755);

  function run(overrides = {}) {
    const env = { ...process.env };
    for (const key of ['RUSTFLAGS', 'CARGO_ENCODED_RUSTFLAGS', 'CFLAGS', 'CXXFLAGS', 'HOST_CFLAGS', 'TARGET_CFLAGS', 'CFLAGS_aarch64_apple_darwin', 'CC_SHELL_ESCAPED_FLAGS', 'CARGO_TARGET_DIR']) delete env[key];
    Object.assign(env, {
      PATH: [bin, path.dirname(process.execPath), env.PATH].join(path.delimiter),
      MISE_PROJECT_ROOT: root, GITHUB_WORKSPACE: checkout,
      CARGO_HOME: cargo, RUSTUP_HOME: rustup,
      SANDBOX_DEV_BINARIES: 'trogon-sandbox-dev trogon-sandbox-darwin-image',
      RECORDING_FILE: path.join(directory, 'record.json'),
      PROBE_SOURCE: path.join(checkout, 'rsworkspace/probe.c'),
      ...overrides,
    });
    const result = spawnSync('/bin/bash', [task], { cwd: checkout, env, encoding: 'utf8' });
    assert.equal(result.status, 0, result.stderr);
    return JSON.parse(fs.readFileSync(env.RECORDING_FILE, 'utf8'));
  }
  return { checkout, cargo, rustup, sysroot, run };
}

function remaps(f) {
  return [[f.checkout, '/workspace'], [f.cargo, '/cargo'], [f.rustup, '/rustup'], [f.sysroot, '/rust-toolchain']]
    .flatMap(([directory, target]) => [...new Set([directory, fs.realpathSync(directory)])].map(source => `${source}=${target}`));
}

function verifyRustMaps(record, f) {
  const flags = record.flags.CARGO_ENCODED_RUSTFLAGS?.split(separator) ?? [];
  for (const mapping of remaps(f)) assert.ok(flags.includes(`--remap-path-prefix=${mapping}`), 'Rust build must receive source and toolchain path mappings');
  assert.equal(record.flags.CARGO_TARGET_DIR, null);
  assert.deepEqual(record.argv, ['build', '--locked', '--release', '--package', 'trogon-sandbox-dev', '--bin', 'trogon-sandbox-dev', '--package', 'trogon-sandbox-darwin-runtime', '--bin', 'trogon-sandbox-darwin-image']);
  return flags;
}

test('release build remaps actual native compiler paths and preserves inherited text flags', (t) => {
  const f = fixture(t);
  const record = f.run({ RUSTFLAGS: '-C debuginfo=1\n--cfg retained_flag', CFLAGS: '-DRETAINED_NATIVE=1', CXXFLAGS: '-O1', HOST_CFLAGS: '-DHOST_RETAINED=1', TARGET_CFLAGS: '-DTARGET_RETAINED=1', CFLAGS_aarch64_apple_darwin: '-DTARGET_SPECIFIC=1', PROBE_NATIVE: '1' });
  assert.equal(record.native.status, 0, record.native.stderr);
  assert.ok(record.native.stdout.includes('"/workspace/rsworkspace/probe.c"'), 'native __FILE__ must contain the stable checkout prefix');
  const flags = verifyRustMaps(record, f);
  assert.deepEqual(flags.slice(0, 4), ['-C', 'debuginfo=1', '--cfg', 'retained_flag']);
  assert.equal(record.flags.RUSTFLAGS, '-C debuginfo=1\n--cfg retained_flag');
  assert.ok(record.flags.CFLAGS.startsWith('-DRETAINED_NATIVE=1 @'));
  assert.ok(record.flags.CXXFLAGS.startsWith('-O1 @'));
  assert.equal(record.flags.HOST_CFLAGS, '-DHOST_RETAINED=1');
  assert.equal(record.flags.TARGET_CFLAGS, '-DTARGET_RETAINED=1');
  assert.equal(record.flags.CFLAGS_aarch64_apple_darwin, '-DTARGET_SPECIFIC=1');
  assert.equal(record.flags.CC_SHELL_ESCAPED_FLAGS, null);
  assert.equal(record.response.mode, 0o600);
  assert.doesNotMatch(record.response.path, /\s/);
  assert.equal(fs.existsSync(record.response.path), false, 'only the owned response file must be reclaimed');
  for (const mapping of remaps(f)) {
    assert.ok(record.response.contents.includes(`"-ffile-prefix-map=${mapping}"`));
    assert.ok(record.response.contents.includes(`"-fdebug-prefix-map=${mapping}"`));
  }
});

test('encoded Rust flags retain precedence and quoted native flag parsing stays unchanged', (t) => {
  const f = fixture(t);
  const encoded = ['--cfg', 'retained_encoded', '-Clink-arg=contains space'].join(separator);
  const native = '-DNAME="retained value"';
  const record = f.run({ RUSTFLAGS: '--cfg ignored_text', CARGO_ENCODED_RUSTFLAGS: encoded, CFLAGS: native, CC_SHELL_ESCAPED_FLAGS: '1' });
  const flags = verifyRustMaps(record, f);
  assert.deepEqual(flags.slice(0, 3), encoded.split(separator));
  assert.ok(!flags.includes('ignored_text'));
  assert.equal(record.flags.RUSTFLAGS, '--cfg ignored_text');
  assert.ok(record.flags.CFLAGS.startsWith(`${native} @`));
  assert.equal(record.flags.CC_SHELL_ESCAPED_FLAGS, '1');
});

test('explicit empty encoded Rust flags still override the text representation', (t) => {
  const f = fixture(t);
  const record = f.run({ RUSTFLAGS: '--cfg ignored_text', CARGO_ENCODED_RUSTFLAGS: '' });
  const flags = verifyRustMaps(record, f);
  assert.ok(flags.every(flag => flag.startsWith('--remap-path-prefix=')));
});


test('release defaults supply mappings without requiring inherited flag variables', (t) => {
  const f = fixture(t);
  const record = f.run();
  const flags = verifyRustMaps(record, f);
  assert.ok(flags.every(flag => flag.startsWith('--remap-path-prefix=')));
  assert.ok(record.flags.CFLAGS.startsWith('@'));
  assert.ok(record.flags.CXXFLAGS.startsWith('@'));
});
