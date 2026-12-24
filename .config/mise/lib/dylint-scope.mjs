// Decides which Rust packages a Dylint run covers. Lints are crate-local, so a
// pull request only needs the packages it changes linted (their workspace
// dependencies are linted too, as they are built), unless it changes something
// every package is linted with.
import fs from 'node:fs';
import path from 'node:path';
import { execFileSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';

export const FULL_TRIGGERS = [
  /^rsworkspace\/Cargo\.toml$/,
  /^rsworkspace\/rust-toolchain\.toml$/,
  /^rsworkspace\/dylints\//,
  /^rsworkspace\/clippy\.toml$/,
  /^\.github\/workflows\/ci-dylint\.yml$/,
  /^\.github\/actions\/setup-rust\//,
  /^\.config\/mise\/tasks\/github\/workflows\/ci-dylint\//,
  /^\.config\/mise\/lib\/rustup-path\.sh$/,
  /^\.config\/mise\/lib\/dylint-target-lock\.py$/,
  /^\.config\/mise\/lib\/dylint-scope\.mjs$/,
];

// Mirrors the workspace members in rsworkspace/Cargo.toml.
const MEMBER_DIR = /^(crates\/[^/]+\/[^/]+|wasm-components\/[^/]+|cli\/[^/]+)$/;
export const PACKAGE_NAME = /^[A-Za-z0-9_-]+$/;

// Name of the [package] a Cargo.toml declares, or null for a manifest without one.
export function packageName(manifest) {
  let inPackage = false;
  for (const line of manifest.split('\n')) {
    const section = line.match(/^\s*\[([^\]]+)\]\s*(#.*)?$/);
    if (section) { inPackage = section[1].trim() === 'package'; continue; }
    const name = inPackage && line.match(/^\s*name\s*=\s*"([^"]+)"/);
    if (name) return name[1];
  }
  return null;
}

// Name of the workspace member that owns a file, or null when none does.
export function ownerOf(file, workspaceRoot) {
  if (!file.startsWith('rsworkspace/')) return null;
  let dir = path.posix.dirname(file.slice('rsworkspace/'.length));
  while (dir !== '.') {
    if (MEMBER_DIR.test(dir)) {
      try {
        return packageName(fs.readFileSync(path.join(workspaceRoot, 'rsworkspace', dir, 'Cargo.toml'), 'utf8'));
      } catch {
        return null; // the package was deleted, so there is nothing left to lint
      }
    }
    dir = path.posix.dirname(dir);
  }
  return null;
}

// scope({files, event, fullLabel, workspaceRoot}) -> {packages, checkLockfile}
// packages is "all", "" (nothing to lint) or space separated package names.
export function scope({ files, event, fullLabel, workspaceRoot }) {
  if (event !== 'pull_request' || fullLabel || files === null) return { packages: 'all', checkLockfile: true };
  if (files.some((file) => FULL_TRIGGERS.some((trigger) => trigger.test(file)))) {
    return { packages: 'all', checkLockfile: true };
  }
  const names = new Set();
  for (const file of files) {
    const name = ownerOf(file, workspaceRoot);
    if (name === null) continue;
    if (!PACKAGE_NAME.test(name)) throw new Error(`unsafe package name: ${name}`);
    names.add(name);
  }
  return { packages: [...names].sort().join(' '), checkLockfile: false };
}

// Files a pull request changes, read from the merge commit the checkout holds.
// null when the history cannot say, which selects the whole workspace.
export function changedFiles(cwd) {
  try {
    const out = execFileSync('git', ['diff', '--no-renames', '--name-only', '-z', 'HEAD^1', 'HEAD', '--'], {
      cwd, encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'],
    });
    return out.split('\0').filter(Boolean);
  } catch {
    return null;
  }
}

if (process.argv[1] && fs.realpathSync(process.argv[1]) === fs.realpathSync(fileURLToPath(import.meta.url))) {
  const root = process.env.GITHUB_WORKSPACE || process.cwd();
  const event = process.env.GITHUB_EVENT_NAME;
  const fullLabel = process.env.CI_FULL === 'true';
  const files = event === 'pull_request' && !fullLabel ? changedFiles(root) : [];
  const result = scope({ files, event, fullLabel, workspaceRoot: root });
  const lines = `packages=${result.packages}\ncheck-lockfile=${result.checkLockfile}\n`;
  if (process.env.GITHUB_OUTPUT) fs.appendFileSync(process.env.GITHUB_OUTPUT, lines);
  process.stdout.write(lines);
}
