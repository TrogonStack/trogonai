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
`rsworkspace/dylints`, plus content hashes of the local library artifacts it
produced, with the lock. When the hash or artifacts differ from the last
successful build, we
remove the local lint library's Cargo artifacts before running the command, so
Dylint rebuilds it from this checkout's rules. The marker is removed before
every command and written only after success, so a failed or interrupted run
leaves no marker and the next run rebuilds instead of trusting a stale or
partial library.

This process holds the lock until the command and every process it started have
exited. The lock descriptor is inherited by the command's process tree and by
the cleanup subprocess, so a killed wrapper does not release the lock while
Cargo is still cleaning the shared library directory. Catchable termination
signals sent to the wrapper are forwarded to the active subprocess.

Dylint bypasses the cargo wrapper, so on a machine that budgets build memory
with mbx its compiles would go uncounted. When mbx is installed we hold a
reservation for the command. A helper process holds it rather than wrapping the
command, because a terminated `mbx reserve` leaves its command running.
"""

import fcntl
import hashlib
import json
import os
from pathlib import Path
import shutil
import signal
import subprocess
import sys
import tomllib


MARKER_NAME = ".dylints-hash"
FORWARDED_SIGNALS = (signal.SIGTERM, signal.SIGINT, signal.SIGHUP, signal.SIGQUIT)
RESERVED_MEMORY = "5GiB"
RESERVED_JOBS = "2"
active_child = None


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
        if not isinstance(package, dict) or not isinstance(package.get("name"), str):
            continue
        name = package["name"]
        lib = data.get("lib")
        lib_name = (
            lib["name"]
            if isinstance(lib, dict) and isinstance(lib.get("name"), str)
            else name.replace("-", "_")
        )
        packages.append((name, lib_name, manifest))
    return packages


def local_library_artifacts(workspace_root, directory):
    libraries = directory / "libraries"
    if not libraries.is_dir():
        return {}
    packages = local_dylint_packages(workspace_root)
    if not packages:
        return {}
    prefixes = [f"lib{lib_name}" for _, lib_name, _ in packages]
    artifacts = {}
    for toolchain_dir in sorted(libraries.iterdir()):
        release = toolchain_dir / "release"
        if not release.is_dir():
            continue
        for path in sorted(release.iterdir()):
            if not path.is_file():
                continue
            if not any(
                path.name == prefix
                or path.name.startswith(prefix + "@")
                or path.name.startswith(prefix + ".")
                for prefix in prefixes
            ):
                continue
            digest = hashlib.sha256()
            with path.open("rb") as source:
                for chunk in iter(lambda: source.read(65536), b""):
                    digest.update(chunk)
            artifacts[path.relative_to(directory).as_posix()] = digest.hexdigest()
    return artifacts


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
        for name, _, manifest in packages:
            returncode = run_forwarding(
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
                pass_fds=(lock,),
            )
            if returncode != 0:
                raise subprocess.CalledProcessError(returncode, ["cargo", "clean", name])


def forward_signal(signum, _frame):
    child = active_child
    if child is None or child.poll() is not None:
        terminate_with_signal(signum)
        return
    try:
        child.send_signal(signum)
    except ProcessLookupError:
        terminate_with_signal(signum)


def run_forwarding(command, **kwargs):
    global active_child
    previous_mask = signal.pthread_sigmask(signal.SIG_BLOCK, FORWARDED_SIGNALS)

    def restore_child_mask():
        signal.pthread_sigmask(signal.SIG_SETMASK, previous_mask)

    try:
        child = subprocess.Popen(command, preexec_fn=restore_child_mask, **kwargs)
        active_child = child
    finally:
        signal.pthread_sigmask(signal.SIG_SETMASK, previous_mask)
    try:
        return child.wait()
    finally:
        active_child = None


def terminate_with_signal(signum):
    try:
        signal.signal(signum, signal.SIG_DFL)
    except (OSError, ValueError):
        pass
    os.kill(os.getpid(), signum)
    return 128 + signum


def read_marker(marker):
    try:
        data = json.loads(marker.read_text())
    except (FileNotFoundError, OSError, json.JSONDecodeError):
        return None, None
    if not isinstance(data, dict) or not isinstance(data.get("hash"), str):
        return None, None
    artifacts = data.get("artifacts")
    if not isinstance(artifacts, dict):
        return data["hash"], None
    return data["hash"], artifacts


def reserve_build_memory():
    """Wait for mbx to grant build memory; closing the result's stdin frees it."""
    mbx = shutil.which("mbx")
    if mbx is None:
        return None
    print(f"Waiting for {RESERVED_MEMORY} of build memory", file=sys.stderr, flush=True)
    holder = subprocess.Popen(
        [mbx, "reserve", "--memory", RESERVED_MEMORY, "--cpus", RESERVED_JOBS]
        + ["--", "sh", "-c", "echo granted; exec cat >/dev/null"],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
    )
    if holder.stdout.readline() != b"granted\n":
        holder.stdin.close()
        holder.wait()
        print("mbx granted no build memory; running without it", file=sys.stderr, flush=True)
        return None
    os.environ.setdefault("CARGO_BUILD_JOBS", RESERVED_JOBS)
    return holder


def pinned_dylint(command, workspace_root):
    # Cargo searches CARGO_HOME/bin before PATH for subcommands. A global
    # installation there can silently select an older driver than mise pins.
    def binary(name):
        return subprocess.check_output(["mise", "which", name], text=True).strip()

    flags = (workspace_root / "dylints/driver/rollout.rustflags").read_text().split()
    os.environ["DYLINT_RUSTFLAGS"] = " ".join([*flags, os.environ.get("DYLINT_RUSTFLAGS", "")]).strip()
    os.environ["PATH"] = str(Path(binary("dylint-link")).parent) + os.pathsep + os.environ["PATH"]
    return [binary("cargo-dylint"), *command[1:]]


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
    is_dylint = command[:2] == ["cargo", "dylint"]
    if is_dylint:
        command = pinned_dylint(command, workspace_root)
    directory = target / "dylint"
    directory.mkdir(parents=True, exist_ok=True)
    lock = os.open(directory / ".run-lock", os.O_RDWR | os.O_CREAT, 0o666)
    try:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except BlockingIOError:
        print(f"Waiting for another Dylint run in {directory}", file=sys.stderr, flush=True)
        fcntl.flock(lock, fcntl.LOCK_EX)
    os.set_inheritable(lock, True)

    for signum in FORWARDED_SIGNALS:
        signal.signal(signum, forward_signal)

    expected_hash = dylints_digest(workspace_root) if workspace_root else None
    marker = directory / MARKER_NAME
    if expected_hash is not None:
        recorded_hash, recorded_artifacts = read_marker(marker)
        stale = recorded_hash != expected_hash
        if not stale:
            stale = local_library_artifacts(workspace_root, directory) != recorded_artifacts
        if stale:
            marker.unlink(missing_ok=True)
            try:
                invalidate_local_libraries(workspace_root, directory, lock)
            except subprocess.CalledProcessError as error:
                if error.returncode < 0:
                    return terminate_with_signal(-error.returncode)
                sys.exit(f"could not invalidate stale Dylint libraries: {error}")
            except OSError as error:
                sys.exit(f"could not invalidate stale Dylint libraries: {error}")
        marker.unlink(missing_ok=True)

    holder = reserve_build_memory() if is_dylint else None
    try:
        returncode = run_forwarding(command, pass_fds=(lock,))
    finally:
        if holder is not None:
            holder.stdin.close()
            holder.wait()
    if returncode == 0:
        if expected_hash is not None:
            payload = {
                "hash": expected_hash,
                "artifacts": local_library_artifacts(workspace_root, directory),
            }
            temporary = marker.with_name(f"{MARKER_NAME}.{os.getpid()}")
            temporary.write_text(json.dumps(payload, sort_keys=True) + "\n")
            os.replace(temporary, marker)
        return 0
    if returncode < 0:
        return terminate_with_signal(-returncode)
    return returncode


if __name__ == "__main__":
    sys.exit(main())
