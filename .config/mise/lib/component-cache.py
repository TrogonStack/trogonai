"""A content-addressed cache for `mise run harness:components`.

Usage:
  component-cache.py key
  component-cache.py restore CACHE_DIR KEY   exit 0 on a hit, 1 on a miss
  component-cache.py store CACHE_DIR KEY

The key digests everything the component builds read from this machine: every
file of every path package the guest crates (those declaring
`[package.metadata.wasm-guest]`, and `standalone/*`) depend on through normal
and build dependencies, followed transitively, the workspace manifests, lockfiles,
`.cargo/`, `wit/`, `wasm-shared/`, the toolchain pin, the component tasks and
this file, the rustc, cargo, wasm-tools and wasi-sdk builds, the user's Cargo
config and the environment variables that change what rustc or the C compiler
emit. Crates from a registry or git are pinned by the lockfiles.

`store` checks that claim before writing: every local file rustc's dep-info
says the builds read must be one the key hashed, and the tree must still hash
to KEY after the build. Otherwise it stores nothing, so a missed input costs a
rebuild, never a stale component.

An entry is a directory renamed into place whole, so a reader sees all of it or
none of it. `restore` checks each file against the entry's manifest, which also
catches an entry being pruned while it is copied.
"""

import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import time

SCHEMA = 'trogonai-component-cache-v1'
KEEP_ENTRIES = 24
REPO = Path(__file__).resolve().parents[3]
WORKSPACE = REPO / 'rsworkspace'
TASKS = REPO / '.config/mise/tasks/harness'
OUTPUT = WORKSPACE / 'target/components'
MANIFEST = 'cache-manifest.json'
# Package subdirectories a library build never reads. A file there that a
# build does read still shows up in dep-info, so `store` refuses to cache it.
NOT_BUILT = {'target', 'tests', 'benches', 'examples', 'fuzz'}
SHARED_INPUTS = (
    'rsworkspace/Cargo.toml',
    'rsworkspace/Cargo.lock',
    'rsworkspace/rust-toolchain.toml',
    'rsworkspace/.cargo',
    'rsworkspace/wit',
    'rsworkspace/wasm-shared',
    '.config/mise/config.toml',
    '.config/mise/lib/component-cache.py',
)
ENV_PREFIXES = ('CARGO_', 'RUST', 'CC', 'CXX', 'AR', 'CFLAGS', 'CXXFLAGS', 'BINDGEN', 'WASI', 'LIBCLANG')
# Variables that change how a build runs, not what it emits. The task itself
# sets everything else it needs, so an unexpected variable only costs a miss.
ENV_IGNORED = {
    'CARGO_BUILD_JOBS', 'CARGO_TERM_COLOR', 'CARGO_TERM_PROGRESS_WHEN', 'CARGO_HOME',
    'RUSTC_WRAPPER', 'RUST_BACKTRACE', 'RUST_LOG', 'RUST_TEST_THREADS', 'RUSTUP_HOME', 'RUSTUP_TOOLCHAIN',
}


def sha256(data):
    return hashlib.sha256(data).hexdigest()


def file_sha256(path):
    return sha256(path.read_bytes())


def run(*command, cwd=WORKSPACE):
    return subprocess.run(command, cwd=cwd, check=True, capture_output=True, text=True).stdout


def files_under(path, skip=frozenset()):
    """The files at or under `path`, sorted, leaving out its children named in `skip`."""
    if path.is_file():
        return [path]
    return sorted(
        p for p in path.rglob('*') if p.is_file() and p.relative_to(path).parts[0] not in skip
    )


def metadata(manifest):
    out = json.loads(run('cargo', 'metadata', '--format-version', '1', '--no-deps', '--manifest-path', str(manifest)))
    return {Path(p['manifest_path']).parent: p for p in out['packages']}, Path(out['target_directory'])


def package_closure():
    """Every path package the components build from, as directories, and the target directories they build into.

    The roots are the workspace crates that declare `[package.metadata.wasm-guest]`
    (what Bazel builds them from too) and the standalone guests.
    """
    packages, target = metadata(WORKSPACE / 'Cargo.toml')
    targets = {target}
    pending = [d for d, p in packages.items() if 'wasm-guest' in (p['metadata'] or {})]
    for manifest in sorted(WORKSPACE.glob('standalone/*/Cargo.toml')):
        found, target = metadata(manifest)
        packages.update(found)
        targets.add(target)
        pending.append(manifest.parent)
    seen = set()
    while pending:
        directory = pending.pop()
        if directory in seen:
            continue
        seen.add(directory)
        if directory not in packages:
            packages.update(metadata(directory / 'Cargo.toml')[0])
        for dep in packages[directory]['dependencies']:
            if dep.get('path') and dep['kind'] != 'dev':
                pending.append(Path(dep['path']))
    return sorted(seen), targets


def input_files():
    directories, targets = package_closure()
    files = set(TASKS.glob('component*'))
    for directory in directories:
        files.update(files_under(directory, NOT_BUILT))
    for name in SHARED_INPUTS:
        files.update(files_under(REPO / name))
    return sorted(files), targets


def tool_versions():
    wasm_tools = run('mise', 'which', 'wasm-tools', '--tool', 'wasm-tools@' + run('mise', 'current', 'wasm-tools').strip())
    wasi_sdk = Path(os.environ.get('WASI_SDK_PATH') or run('mise', 'where', 'github:WebAssembly/wasi-sdk').strip())
    cargo_home = Path(os.environ.get('CARGO_HOME', Path.home() / '.cargo'))
    return {
        'rustc': run('rustc', '-vV'),
        'cargo': run('cargo', '-V'),
        'wasm-tools': file_sha256(Path(wasm_tools.strip())),
        'wasi-sdk': str(wasi_sdk) + run(str(wasi_sdk / 'bin/clang'), '--version'),
        # Cargo reads its home config and a .cargo/ in every directory above
        # the workspace. Contents only: the key must not depend on where the
        # checkout lives.
        'cargo-config': sorted(
            file_sha256(path)
            for directory in (cargo_home, *(parent / '.cargo' for parent in WORKSPACE.parents))
            for name in ('config', 'config.toml')
            if (path := directory / name).is_file()
        ),
        'env': {
            name: value
            for name, value in sorted(os.environ.items())
            if name.startswith(ENV_PREFIXES) and name not in ENV_IGNORED
        },
    }


def compute_key():
    files, targets = input_files()
    lines = [SCHEMA, json.dumps(tool_versions(), sort_keys=True)]
    lines += [f'{file_sha256(p)}  {p.relative_to(REPO).as_posix()}' for p in files]
    return sha256('\n'.join(lines).encode()), files, targets


def dep_info_paths(targets):
    """Every checkout path rustc's dep-info says the last component builds read, or None without dep-info."""
    infos = [info for target in targets for info in target.glob('wasm32-*/release/*.d')]
    if not infos:
        return None
    paths = set()
    for info in infos:
        for line in info.read_text().splitlines():
            if line.startswith('#') or ': ' not in line:
                continue
            for raw in re.split(r'(?<!\\) ', line.split(': ', 1)[1]):
                path = Path(os.path.normpath(raw.replace('\\ ', ' ').strip()))
                if path.is_absolute() and path.is_relative_to(REPO) and not any(path.is_relative_to(t) for t in targets):
                    # wit-bindgen lists the wit/ directories it reads whole.
                    paths.update(files_under(path) if path.is_dir() else [path])
    return paths


def manifest_of(directory):
    return {
        p.relative_to(directory).as_posix(): file_sha256(p)
        for p in files_under(directory)
        if p.name != MANIFEST
    }


def matches_provenance(directory):
    """Whether every provenance record under `directory` holds, and every artifact has one."""
    recorded = set()
    for record_path in directory.rglob('provenance.json'):
        for name, digest in json.loads(record_path.read_text())['artifacts'].items():
            artifact = record_path.parent / name
            if not artifact.is_file() or file_sha256(artifact) != digest:
                return False
            recorded.add(artifact)
    return bool(recorded) and recorded == set(directory.rglob('*.wasm'))


def staged_copy(source, parent, prefix, place):
    """Copy `source` to a fresh directory under `parent` and hand it to `place`, removing whatever `place` leaves."""
    parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix=prefix, dir=parent) as staging:
        copy = Path(staging) / 'copy'
        shutil.copytree(source, copy)
        return place(copy)


def restore(cache, key):
    entry = cache / key
    if not (entry / MANIFEST).is_file():
        return 1

    def place(copy):
        if manifest_of(copy) != json.loads((copy / MANIFEST).read_text()):
            print(f'component-cache: entry {key} does not match its manifest; rebuilding', file=sys.stderr)
            return 1
        (copy / MANIFEST).unlink()
        shutil.rmtree(OUTPUT, ignore_errors=True)
        copy.rename(OUTPUT)
        return 0

    if staged_copy(entry, OUTPUT.parent, '.components-', place):
        return 1
    os.utime(entry)
    print(f'component-cache: restored target/components from {entry}')
    return 0


def store(cache, key):
    now, files, targets = compute_key()
    if now != key:
        print('component-cache: the sources changed during the build; not storing it', file=sys.stderr)
        return 0
    read = dep_info_paths(targets)
    if read is None:
        print('component-cache: no dep-info beside the builds; not storing them', file=sys.stderr)
        return 0
    unhashed = sorted(str(p.relative_to(REPO)) for p in read - set(files))
    if unhashed:
        print(f'component-cache: the builds read files the key does not cover; not storing: {unhashed}',
              file=sys.stderr)
        return 0
    if (cache / key).exists():
        return 0

    def place(copy):
        if not matches_provenance(copy):
            print('component-cache: target/components does not match its provenance records; not storing it',
                  file=sys.stderr)
            return False
        (copy / MANIFEST).write_text(json.dumps(manifest_of(copy), indent=2, sort_keys=True) + '\n')
        try:
            copy.rename(cache / key)
        except OSError:
            return False  # Another checkout stored the same key first.
        return True

    if staged_copy(OUTPUT, cache, '.staging-', place):
        print(f'component-cache: stored target/components as {cache / key}')
        prune(cache)
    return 0


def prune(cache):
    entries = sorted(
        (p for p in cache.iterdir() if p.is_dir() and not p.name.startswith('.')),
        key=lambda p: p.stat().st_mtime,
        reverse=True,
    )
    for entry in entries[KEEP_ENTRIES:]:
        shutil.rmtree(entry, ignore_errors=True)
    for staging in cache.glob('.staging-*'):
        if time.time() - staging.stat().st_mtime > 3600:
            shutil.rmtree(staging, ignore_errors=True)


def main(argv):
    if argv[1:] == ['key']:
        print(compute_key()[0])
        return 0
    if len(argv) == 4 and argv[1] in ('restore', 'store'):
        action = restore if argv[1] == 'restore' else store
        return action(Path(argv[2]), argv[3])
    sys.exit(__doc__)


if __name__ == '__main__':
    sys.exit(main(sys.argv))
