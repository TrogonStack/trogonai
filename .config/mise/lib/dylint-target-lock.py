#!/usr/bin/env python3
"""Run a `cargo dylint` command while holding its target directory's lock.

Usage, from the Cargo workspace root: dylint-target-lock.py <command> [args...]

Dylint builds the lint libraries, then loads them into a driver process for
each crate. Cargo's own locks cover those two steps separately, so a second run
that shares the target directory (through `CARGO_TARGET_DIR`) from another
checkout rebuilds a library while the first run uses it. `dylint-link` copies
the new library over the loaded file in place, which crashes the first run's
driver with SIGSEGV or SIGBUS. Had it not crashed, its remaining crates would
have been linted with the other checkout's rules.

The lock also covers a second problem: Cargo tracks the local lint crate's
sources by relative path and modification time, so a checkout whose lint
sources are older than the last build in a shared target directory counts as
fresh and reuses the other checkout's library. We record a content hash of
`rsworkspace/dylints` with the lock. When it differs from the last successful
build, we remove the local lint library's Cargo artifacts before running the
command, so Dylint rebuilds it from this checkout's rules. A failed run leaves
no hash recorded, so the next run rebuilds instead of trusting a stale or
partial library.

This process holds the lock until the command and every process it started have
exited. The lock descriptor is inherited by the command's process tree and by
the cleanup subprocess, so a killed wrapper does not release the lock while
Cargo is still cleaning the shared library directory.
"""

import fcntl
import hashlib
import json
import os
from pathlib import Path
import signal
import subprocess
import sys
import tomllib


MARKER_NAME = ".dylints-hash"


def metadata():
    result = subprocess.run(
        ["cargo", "metadata", "--no-deps", "--format-version", "1"],
        check=True,
        stdout=subprocess.PIPE,
    )
    return json.loads(result.stdout)


def dylints_digest(workspace_root):
    directory = workspace_root / "dylints"
    if not directory.is_dir():
        return None
    digest = hashlib.sha256()
    for root, directories, files in os.walk(directory):
        directories[:] = sorted(name for name in directories if name not in {"target", ".git"})
        relative_root = Path(root).relative_to(directory)
        for name in sorted(files):
            path = Path(root) / name
            relative = (relative_root / name).as_posix()
            digest.update(relative.encode("utf-8", "surrogateescape"))
            digest.update(b"\0")
            if path.is_symlink():
                digest.update(b"L")
                digest.update(os.readlink(path).encode("utf-8", "surrogateescape"))
            else:
                digest.update(b"F")
                with path.open("rb") as source:
                    for chunk in iter(lambda: source.read(65536), b""):
                        digest.update(chunk)
            digest.update(b"\0")
    return digest.hexdigest()


def local_dylint_packages(workspace_root):
    directory = workspace_root / "dylints"
    packages = []
    if not directory.is_dir():
        return packages
    for root, directories, files in os.walk(directory):
        directories[:] = sorted(name for name in directories if name not in {"target", ".git"})
        if "Cargo.toml" not in files:
            continue
        manifest = Path(root) / "Cargo.toml"
        with manifest.open("rb") as source:
            data = tomllib.load(source)
        package = data.get("package")
        if isinstance(package, dict) and isinstance(package.get("name"), str):
            packages.append((package["name"], manifest))
    return packages


def invalidate_local_libraries(workspace_root, directory, lock):
    libraries = directory / "libraries"
    if not libraries.is_dir():
        return
    packages = local_dylint_packages(workspace_root)
    if not packages:
        return
    for toolchain_dir in sorted(libraries.iterdir()):
        if not toolchain_dir.is_dir():
            continue
        for name, manifest in packages:
            subprocess.run(
                [
                    "cargo",
                    "clean",
                    "--release",
                    "--package",
                    name,
                    "--target-dir",
                    str(toolchain_dir),
                ],
                cwd=manifest.parent,
                check=True,
                pass_fds=(lock,),
            )


def main():
    command = sys.argv[1:]
    if not command:
        sys.exit("usage: dylint-target-lock.py <command> [args...]")
    try:
        metadata_object = metadata()
        target = Path(metadata_object["target_directory"])
        workspace_root_value = metadata_object.get("workspace_root")
        workspace_root = Path(workspace_root_value) if workspace_root_value else None
    except subprocess.CalledProcessError as error:
        sys.exit(error.returncode)
    except (KeyError, TypeError) as error:
        sys.exit(f"invalid cargo metadata: {error}")
    directory = target / "dylint"
    directory.mkdir(parents=True, exist_ok=True)
    lock = os.open(directory / ".run-lock", os.O_RDWR | os.O_CREAT, 0o666)
    try:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except BlockingIOError:
        print(f"Waiting for another Dylint run in {directory}", file=sys.stderr, flush=True)
        fcntl.flock(lock, fcntl.LOCK_EX)
    os.set_inheritable(lock, True)

    expected_hash = dylints_digest(workspace_root) if workspace_root else None
    marker = directory / MARKER_NAME
    if expected_hash is not None:
        try:
            recorded_hash = marker.read_text().strip()
        except FileNotFoundError:
            recorded_hash = None
        if recorded_hash != expected_hash:
            marker.unlink(missing_ok=True)
            try:
                invalidate_local_libraries(workspace_root, directory, lock)
            except (OSError, subprocess.CalledProcessError) as error:
                sys.exit(f"could not invalidate stale Dylint libraries: {error}")

    process = subprocess.Popen(command, pass_fds=(lock,))
    returncode = process.wait()
    if returncode == 0:
        if expected_hash is not None:
            temporary = marker.with_name(f"{MARKER_NAME}.{os.getpid()}")
            temporary.write_text(expected_hash + "\n")
            os.replace(temporary, marker)
        return 0
    if returncode < 0:
        signum = -returncode
        try:
            signal.signal(signum, signal.SIG_DFL)
        except (OSError, ValueError):
            pass
        os.kill(os.getpid(), signum)
        return 128 + signum
    return returncode


if __name__ == "__main__":
    sys.exit(main())
