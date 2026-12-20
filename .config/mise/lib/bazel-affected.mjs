// Decides which Bazel packages a pull request's manifest and lockfile changes
// need built: the workspace members whose Cargo.toml changed, and those that
// consume a package Cargo.lock or MODULE.bazel.lock changed. Dependents of
// those members are left to the full run.
import fs from 'node:fs';
import path from 'node:path';
import { execFileSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';
import { changedFiles, workspaceMembers } from './rust-affected.mjs';

const CARGO_LOCK = 'rsworkspace/Cargo.lock';
const MODULE_LOCK = 'MODULE.bazel.lock';
const CRATE_EXTENSION = '@@rules_rust+//crate_universe:extensions.bzl%crate';
// The wasm hub locks the versions rsworkspace/Cargo.lock pins.
const CRATE_HUBS = ['crates', 'crates_wasm'];

// Cargo.lock packages by "name version".
export function lockPackages(lockfile) {
  const packages = new Map();
  for (const block of lockfile.split('[[package]]').slice(1)) {
    const entry = block.split('\n[')[0].trim();
    const name = /^name = "(.*)"$/m.exec(entry)[1];
    const version = /^version = "(.*)"$/m.exec(entry)[1];
    const listed = /^dependencies = \[\n([^\]]*)\]/m.exec(entry)?.[1] ?? '';
    const deps = [...listed.matchAll(/"([^" ]+)(?: ([^" ]+))?[^"]*"/g)];
    packages.set(`${name} ${version}`, { name, version, entry, deps, local: !/^source = /m.test(entry) });
  }
  // A dependency names a version only when the lock holds several.
  const only = new Map([...packages].map(([key, { name }]) => [name, key]));
  for (const pkg of packages.values()) {
    pkg.deps = pkg.deps.map(([, name, version]) => (version ? `${name} ${version}` : only.get(name)));
  }
  return packages;
}

export function changedLockKeys(before, after) {
  return [...after].filter(([key, pkg]) => before.get(key)?.entry !== pkg.entry).map(([key]) => key);
}

// Walks up from each changed package to the first member on every path.
export function consumers(packages, changed, members) {
  const users = new Map();
  for (const [key, { deps }] of packages) {
    for (const dep of deps) {
      if (!users.has(dep)) users.set(dep, []);
      users.get(dep).push(key);
    }
  }
  const known = new Set(members);
  const found = new Set();
  const seen = new Set(changed);
  const queue = [...seen];
  while (queue.length > 0) {
    const key = queue.pop();
    const pkg = packages.get(key);
    if (pkg.local && known.has(pkg.name)) {
      found.add(pkg.name);
      continue;
    }
    for (const user of users.get(key) ?? []) {
      if (seen.has(user)) continue;
      seen.add(user);
      queue.push(user);
    }
  }
  return [...found].sort();
}

// The crate repositories crate_universe generates differently, as lock keys,
// and the files it read that have a new hash.
export function moduleLockChanges(before, after, packages) {
  const [old, now] = [before, after].map((text) => JSON.parse(text).moduleExtensions[CRATE_EXTENSION]?.general);
  const specs = old?.generatedRepoSpecs ?? {};
  const keys = [...packages]
    .filter(([, { name, version }]) => CRATE_HUBS.some((hub) => {
      const repo = `${hub}__${name}-${version.replaceAll('+', '-')}`;
      const spec = now?.generatedRepoSpecs[repo];
      return spec !== undefined && JSON.stringify(spec) !== JSON.stringify(specs[repo]);
    }))
    .map(([key]) => key);
  const inputs = new Set(old?.recordedInputs);
  const files = (now?.recordedInputs ?? [])
    .filter((input) => !inputs.has(input))
    .flatMap((input) => /^FILE:@@\/\/(\S+) /.exec(input)?.[1] ?? []);
  return { keys, files };
}

// members: as workspaceMembers returns them. read(file) gives a file's text
// before and after the change.
export function bazelAffected({ files, members, read }) {
  const manifests = new Set(files);
  const lockChanged = files.includes(CARGO_LOCK);
  const moduleChanged = files.includes(MODULE_LOCK);
  if (lockChanged || moduleChanged) {
    const [before, after] = read(CARGO_LOCK);
    const packages = lockPackages(after);
    const changed = new Set();
    if (lockChanged) for (const key of changedLockKeys(lockPackages(before), packages)) changed.add(key);
    if (moduleChanged) {
      const module = moduleLockChanges(...read(MODULE_LOCK), packages);
      for (const key of module.keys) changed.add(key);
      for (const file of module.files) manifests.add(file);
    }
    for (const name of consumers(packages, changed, members.map((member) => member.name))) {
      manifests.add(`${members.find((member) => member.name === name).dir}/Cargo.toml`);
    }
  }
  return members.filter((member) => manifests.has(`${member.dir}/Cargo.toml`)).map((member) => member.dir).sort();
}

if (process.argv[1] && fs.realpathSync(process.argv[1]) === fs.realpathSync(fileURLToPath(import.meta.url))) {
  const [root, base] = process.argv.slice(2);
  const git = (...args) => execFileSync('git', args, { cwd: root, encoding: 'utf8', maxBuffer: 256 * 1024 * 1024 });
  const files = changedFiles(root, base);
  const forkPoint = git('merge-base', base, 'HEAD').trim();
  const dirs = bazelAffected({
    files,
    members: workspaceMembers(root),
    read: (file) => [git('show', `${forkPoint}:${file}`), fs.readFileSync(path.join(root, file), 'utf8')],
  });
  for (const dir of dirs) {
    if (fs.existsSync(path.join(root, dir, 'BUILD.bazel'))) process.stdout.write(`//${dir}/...\n`);
    else process.stderr.write(`note: ${dir} has no BUILD.bazel, so Bazel does not build it\n`);
  }
}
