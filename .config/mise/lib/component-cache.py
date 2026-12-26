"""A content-addressed cache for `mise run harness:components`.

Usage:
  component-cache.py key
  component-cache.py restore CACHE_DIR KEY   exit 0 on a hit, 1 on a miss
  component-cache.py store CACHE_DIR KEY

The key digests everything the component builds read from this machine: every
file of every path package the guest crates (those declaring
`[package.metadata.wasm-guest]`, and `standalone/*`) depend on through normal
and build dependencies, followed transitively, the parts of the workspace
Cargo.toml and Cargo.lock those packages can see, `.cargo/`, `wit/`, `wasm-shared/`, the toolchain pin, the component tasks and
this file, the rustc, cargo, wasm-tools and wasi-sdk builds, the user's Cargo
config and the environment variables that change what rustc or the C compiler
emit. Crates from a registry or git are pinned by their lock entries. The
checkout's `.git` metadata is not an input: the key deliberately spans commits
whose component sources match, and `restore` records the commit it restored
into beside the build the artifacts came from.

`store` checks that claim before writing: every local source file rustc's
dep-info says the builds read must be one the key hashed, and the tree must
still hash to KEY after the build. Otherwise it stores nothing, so a missed
input costs a rebuild, never a stale component.

An entry is a directory renamed into place whole, so a reader sees all of it or
none of it. `restore` checks each file against the entry's manifest, which also
catches an entry being pruned while it is copied.
Then it writes the provenance records again for this checkout: they name the
commit and digest all of Cargo.toml and Cargo.lock, which the key does not.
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
import tomllib

SCHEMA = 'trogonai-component-cache-v2'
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
    'rsworkspace/rust-toolchain.toml',
    'rsworkspace/.cargo',
    'rsworkspace/wit',
    'rsworkspace/wasm-shared',
    # Crates the guests build from include this one file of the CLI crate.
    'rsworkspace/crates/harness/trogonai-harness-cli/tool_components/constants.rs',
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
    """Every path package the components build from, as {directory: package name}, and the target directories they build into.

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
    return {directory: packages[directory]['name'] for directory in sorted(seen)}, targets


def input_files(directories):
    files = set(TASKS.glob('component*'))
    for directory in directories:
        files.update(files_under(directory, NOT_BUILT))
    for name in SHARED_INPUTS:
        files.update(files_under(REPO / name))
    return sorted(files)


def workspace_inputs(names):
    """The parts of the workspace Cargo.toml and Cargo.lock the guests can see.

    Most edits to either add or bump crates no guest builds, and keying on the
    whole files made each of them a cache miss. A guest build reads the lock
    entries reachable from its own path packages (the lock's edges cover every
    target and dev-dependency, so this over-approximates) and the manifest's
    profiles, lints, patches and `workspace.package`; of
    `[workspace.dependencies]`, only the entries those packages can name.
    """
    lock = tomllib.loads((WORKSPACE / 'Cargo.lock').read_text())
    by_name = {}
    for package in lock['package']:
        by_name.setdefault(package['name'], []).append(package)
    pending = [package for name in names for package in by_name.get(name, [])]
    reached, reached_names = set(), set()
    while pending:
        package = pending.pop()
        entry = json.dumps(package, sort_keys=True)
        if entry in reached:
            continue
        reached.add(entry)
        reached_names.add(package['name'])
        for dependency in package.get('dependencies', []):
            # `name`, `name version` or `name version (source)`.
            name, *version = dependency.split(' ')
            pending += [p for p in by_name.get(name, []) if not version or p['version'] == version[0]]

    manifest = tomllib.loads((WORKSPACE / 'Cargo.toml').read_text())
    workspace = manifest['workspace']
    for key in ('members', 'default-members', 'exclude', 'metadata'):
        workspace.pop(key, None)
    workspace['dependencies'] = {
        key: entry
        for key, entry in workspace.get('dependencies', {}).items()
        if key in reached_names or (isinstance(entry, dict) and entry.get('package') in reached_names)
    }
    return {
        'lock': sorted(reached),
        'manifest': manifest,
    }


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
    closure, targets = package_closure()
    files = input_files(closure)
    # Standalone guests have their own lockfile, hashed with their directory.
    workspace_names = {name for directory, name in closure.items() if not directory.is_relative_to(WORKSPACE / 'standalone')}
    lines = [
        SCHEMA,
        json.dumps(tool_versions(), sort_keys=True),
        json.dumps(workspace_inputs(workspace_names), sort_keys=True),
    ]
    lines += [f'{file_sha256(p)}  {p.relative_to(REPO).as_posix()}' for p in files]
    return sha256('\n'.join(lines).encode()), files, targets


def dep_info_paths(targets):
    """Every checkout source path rustc's dep-info says the last component builds read, or None without dep-info."""
    infos = [info for target in targets for info in target.glob('wasm32-*/release/*.d')]
    if not infos:
        return None
    paths = set()
    git = REPO / '.git'
    for info in infos:
        for line in info.read_text().splitlines():
            if line.startswith('#') or ': ' not in line:
                continue
            for raw in re.split(r'(?<!\\) ', line.split(': ', 1)[1]):
                path = Path(os.path.normpath(raw.replace('\\ ', ' ').strip()))
                if (path.is_absolute() and path.is_relative_to(REPO) and not path.is_relative_to(git)
                        and not any(path.is_relative_to(t) for t in targets)):
                    # wit-bindgen lists the wit/ directories it reads whole.
                    paths.update(files_under(path) if path.is_dir() else [path])
    return paths


def manifest_of(directory):
    return {
        p.relative_to(directory).as_posix(): file_sha256(p)
        for p in files_under(directory)
        if p.name != MANIFEST
    }


def intact(entry):
    """Whether `entry` holds exactly the files its manifest lists."""
    try:
        return manifest_of(entry) == json.loads((entry / MANIFEST).read_text())
    except (OSError, ValueError):
        return False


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


def record_checkout(directory):
    """Rewrite each provenance record under `directory` for this checkout, keeping when and from what its artifacts were built."""
    for record_path in sorted(directory.rglob('provenance.json')):
        built = json.loads(record_path.read_text())
        run('mise', 'run', 'harness:component-provenance', '--', '--output-directory', str(record_path.parent),
            *(str(record_path.parent / name) for name in built['artifacts']))
        record = json.loads(record_path.read_text())
        record |= {'built_at': built['built_at'], 'built_from_commit': built['commit']}
        record_path.write_text(json.dumps(record, indent=2) + '\n')


def restore(cache, key):
    entry = cache / key
    if not (entry / MANIFEST).is_file():
        return 1

    def place(copy):
        if not intact(copy):
            print(f'component-cache: entry {key} does not match its manifest; rebuilding', file=sys.stderr)
            return 1
        (copy / MANIFEST).unlink()
        try:
            record_checkout(copy)
        except subprocess.CalledProcessError as error:
            print(f'component-cache: could not record the provenance of {key}; rebuilding: {error.stderr}', file=sys.stderr)
            return 1
        shutil.rmtree(OUTPUT, ignore_errors=True)
        copy.rename(OUTPUT)
        # The copy keeps the cached mtimes, and Cargo only reruns a build script
        # watching this directory if something in it looks newer.
        os.utime(OUTPUT)
        return 0

    if staged_copy(entry, OUTPUT.parent, '.components-', place):
        return 1
    os.utime(entry)
    print(f'component-cache: restored target/components from {entry}')
    return 0


def store(cache, key):
    if intact(cache / key):
        return 0
    # First, so that no refusal below leaves a cut-off download for CI to upload.
    if (cache / key).exists():
        shutil.rmtree(cache / key)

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
