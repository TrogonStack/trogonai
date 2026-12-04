// Decides which Rust packages a local change needs tested: the packages whose
// files changed since the branch left main, plus every workspace package that
// depends on them (their tests compile against the changed code).
import fs from 'node:fs';
import path from 'node:path';
import { execFileSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';
import { PACKAGE_NAME } from './dylint-scope.mjs';

// Files every package builds with; a change here can break any of them.
export const WORKSPACE_WIDE = [
  /^rsworkspace\/Cargo\.(toml|lock)$/,
  /^rsworkspace\/rust-toolchain\.toml$/,
  /^rsworkspace\/clippy\.toml$/,
  /^rsworkspace\/\.cargo\//,
];

// members: [{name, dir, deps}] from `cargo metadata --no-deps`; dir is the
// package directory relative to the repository root, deps the names of its path
// dependencies. Returns the changed packages, their workspace dependents
// (transitively, minus the changed ones) and the workspace-wide files that changed.
export function affected({ files, members, dependents = true }) {
  // Deepest directory first, so a nested package owns its own files.
  const byDepth = [...members].sort((a, b) => b.dir.length - a.dir.length);
  const changed = new Set();
  for (const file of files) {
    const owner = byDepth.find((member) => file.startsWith(`${member.dir}/`));
    if (owner === undefined) continue;
    if (!PACKAGE_NAME.test(owner.name)) throw new Error(`unsafe package name: ${owner.name}`);
    changed.add(owner.name);
  }
  const known = new Set(members.map((member) => member.name));
  const users = new Map();
  for (const member of members) {
    for (const dep of member.deps) {
      if (!known.has(dep) || dep === member.name) continue;
      if (!users.has(dep)) users.set(dep, new Set());
      users.get(dep).add(member.name);
    }
  }
  const reached = new Set(changed);
  const queue = dependents ? [...changed] : [];
  while (queue.length > 0) {
    for (const user of users.get(queue.pop()) ?? []) {
      if (reached.has(user)) continue;
      reached.add(user);
      queue.push(user);
    }
  }
  return {
    changed: [...changed].sort(),
    dependents: [...reached].filter((name) => !changed.has(name)).sort(),
    workspaceWide: files.filter((file) => WORKSPACE_WIDE.some((pattern) => pattern.test(file))).sort(),
  };
}

const git = (cwd, args) => execFileSync('git', args, { cwd, encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'] });

// Committed, staged, unstaged and untracked files that differ from where the
// branch left `base`.
export function changedFiles(cwd, base) {
  const forkPoint = git(cwd, ['merge-base', base, 'HEAD']).trim();
  const tracked = git(cwd, ['diff', '--no-renames', '--name-only', '-z', forkPoint, '--']);
  const untracked = git(cwd, ['ls-files', '--others', '--exclude-standard', '-z']);
  return [...new Set(`${tracked}${untracked}`.split('\0').filter(Boolean))];
}

export function workspaceMembers(workspaceRoot) {
  const metadata = JSON.parse(execFileSync(
    'cargo', ['metadata', '--format-version', '1', '--no-deps', '--manifest-path', path.join(workspaceRoot, 'rsworkspace/Cargo.toml')],
    { encoding: 'utf8', stdio: ['ignore', 'pipe', 'inherit'], maxBuffer: 256 * 1024 * 1024 },
  ));
  return metadata.packages.map((pkg) => ({
    name: pkg.name,
    dir: path.relative(workspaceRoot, path.dirname(pkg.manifest_path)).split(path.sep).join('/'),
    deps: pkg.dependencies.filter((dep) => dep.path !== undefined).map((dep) => dep.name),
  }));
}

if (process.argv[1] && fs.realpathSync(process.argv[1]) === fs.realpathSync(fileURLToPath(import.meta.url))) {
  const [root, base, dependents] = process.argv.slice(2);
  const result = affected({
    files: changedFiles(root, base),
    members: workspaceMembers(root),
    dependents: dependents !== 'false',
  });
  // One line each, in this order: changed, dependents, workspace-wide files.
  process.stdout.write(`${result.changed.join(' ')}\n${result.dependents.join(' ')}\n${result.workspaceWide.join(' ')}\n`);
}
