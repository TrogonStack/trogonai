"""The task suites the benchmark rig can run.

A suite is either the local ``realrepo/tasks`` directory or a pinned Harbor
registry dataset such as ``terminal-bench/terminal-bench@5``. Either way it
resolves to a directory of Harbor tasks plus a manifest: each task's name,
version and a digest, so a run can say exactly which tasks it ran.

Registry suites are downloaded on first use into ``.cache/suites/`` beside the
experiment, which git ignores. Their task files are third-party content and
are never committed. The reference must pin a revision number or a content
digest, so a cached copy cannot go stale behind the same name.

Usage::

    python realrepo/suites.py fetch terminal-bench/terminal-bench@5
    python realrepo/suites.py manifest terminal-bench/terminal-bench@5
    python realrepo/suites.py manifest realrepo
"""

from __future__ import annotations

import argparse
import asyncio
import fcntl
import hashlib
import json
import os
import re
import shutil
import sys
import tempfile
import tomllib
from dataclasses import dataclass
from pathlib import Path
from typing import Any

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent
CACHE = ROOT / ".cache"
LOCAL = "realrepo"
LOCAL_TASKS = HERE / "tasks"

# org/name@ref, as Harbor writes it. A ref is a revision number or a digest.
REGISTRY = re.compile(
    r"(?P<name>[a-z0-9][a-z0-9._-]*/[a-z0-9][a-z0-9._-]*)@(?P<ref>.+)"
)
PINNED = re.compile(r"[0-9]{1,6}|sha256:[0-9a-f]{64}")
DIGEST = re.compile(r"sha256:[0-9a-f]{64}")
TASK_NAME = re.compile(r"[a-z0-9][a-z0-9-]{0,98}")


class SuiteError(ValueError):
    """A suite reference that cannot be resolved."""


@dataclass(frozen=True)
class Task:
    name: str
    version: str | None
    digest: str


@dataclass(frozen=True)
class Suite:
    name: str  # "realrepo", or the full "org/dataset@ref" of a registry suite
    ref: str | None  # the registry reference; None for a local suite
    root: Path  # the directory holding one directory per task
    tasks: tuple[Task, ...]
    content_hash: str | None = None  # the registry's hash of the whole dataset

    @property
    def names(self) -> frozenset[str]:
        return frozenset(t.name for t in self.tasks)

    def path(self, task: str) -> Path:
        return self.root / task

    def manifest(self) -> dict[str, Any]:
        """What a run records about the suite it ran. A local suite has no
        reference or dataset hash, so it records only its tasks."""
        out: dict[str, Any] = {"suite": self.name}
        if self.ref is not None:
            out["ref"] = self.ref
            out["content_hash"] = self.content_hash
        out["tasks"] = [
            {"name": t.name, "version": t.version, "digest": t.digest}
            for t in self.tasks
        ]
        return out


def is_registry(spec: str) -> bool:
    return REGISTRY.fullmatch(spec) is not None


def suite_name(ref: str) -> str:
    """A registry suite is named by its full reference, org included, so two
    datasets that share a name under different orgs stay distinct."""
    match = REGISTRY.fullmatch(ref)
    if match is None:
        raise SuiteError(f"{ref!r} is not a registry reference (org/name@ref)")
    return f"{match['name']}@{match['ref']}"


def tree_digest(directory: Path) -> str:
    """A digest of every file under ``directory``: names, modes' executable
    bit and bytes, in sorted order."""
    h = hashlib.sha256()
    for path in sorted(directory.rglob("*")):
        if path.is_symlink() or not path.is_file():
            continue
        h.update(path.relative_to(directory).as_posix().encode() + b"\0")
        h.update(b"x" if os.access(path, os.X_OK) else b"-")
        h.update(hashlib.sha256(path.read_bytes()).digest())
    return f"sha256:{h.hexdigest()}"


def task_version(directory: Path) -> str | None:
    """The ``[task] version`` a task.toml declares, if it does."""
    try:
        config = tomllib.loads((directory / "task.toml").read_text())
    except (OSError, tomllib.TOMLDecodeError):
        return None
    version = (config.get("task") or {}).get("version")
    return version if isinstance(version, str) else None


def task_dirs(root: Path) -> list[Path]:
    return sorted(p for p in root.iterdir() if (p / "task.toml").is_file())


def local(path: Path = LOCAL_TASKS) -> Suite:
    path = path.resolve()
    if not path.is_dir():
        raise SuiteError(f"{path.name}: not a directory of tasks")
    tasks = tuple(
        Task(d.name, task_version(d), tree_digest(d)) for d in task_dirs(path)
    )
    if not tasks:
        raise SuiteError(f"{path.name}: holds no tasks")
    name = LOCAL if path == LOCAL_TASKS else path.name
    return Suite(name, None, path, tasks)


def cache_dir(ref: str, cache: Path = CACHE) -> Path:
    match = REGISTRY.fullmatch(ref)
    if match is None:
        raise SuiteError(f"{ref!r} is not a registry reference (org/name@ref)")
    return (
        cache
        / "suites"
        / match["name"].replace("/", "__")
        / match["ref"].replace(":", "-")
    )


def _read_cached(directory: Path, ref: str) -> Suite | None:
    manifest = directory / "manifest.json"
    if not manifest.is_file() or not (directory / "tasks").is_dir():
        return None
    document = json.loads(manifest.read_text())
    if document.get("ref") != ref:
        raise SuiteError(f"{directory.name}: cached manifest is for another reference")
    return from_manifest(document, directory / "tasks")


def from_manifest(document: dict[str, Any], root: Path) -> Suite:
    """Build a suite from a manifest, refusing one the files do not match."""
    ref = document.get("ref")
    if type(ref) is not str:
        raise SuiteError("manifest has no reference")
    tasks = tuple(
        Task(t["name"], t["version"], t["digest"]) for t in document.get("tasks") or []
    )
    for task in tasks:
        if not TASK_NAME.fullmatch(task.name) or not DIGEST.fullmatch(task.digest):
            raise SuiteError("manifest holds a task with a malformed name or digest")
    present = {p.name for p in task_dirs(root)}
    if present != {t.name for t in tasks}:
        raise SuiteError(
            f"{suite_name(ref)}: the cached tasks differ from the manifest"
        )
    # The registry digest cannot be recomputed from the files, so the download
    # also recorded a fingerprint of each task's files to catch a cache edit.
    local_digests = document.get("local_digests")
    if not isinstance(local_digests, dict):
        raise SuiteError(f"{suite_name(ref)}: the cache holds no file fingerprints")
    for task in tasks:
        if task_version(root / task.name) != task.version or local_digests.get(
            task.name
        ) != tree_digest(root / task.name):
            raise SuiteError(
                f"{suite_name(ref)}: {task.name} differs from the manifest"
            )
    return Suite(suite_name(ref), ref, root, tasks, document.get("content_hash"))


async def _download(ref: str, tasks_dir: Path) -> dict[str, Any]:
    from harbor.registry.client.package import PackageDatasetClient

    client = PackageDatasetClient()
    metadata = await client.get_dataset_metadata(ref)
    items = await client.download_dataset(ref, output_dir=tasks_dir, export=True)
    tasks = []
    local_digests = {}
    for item in items:
        digest = getattr(item.id, "ref", None)
        directory = Path(item.downloaded_path)
        if not isinstance(digest, str) or not DIGEST.fullmatch(digest):
            raise SuiteError("the registry returned a task without a digest")
        if directory.parent.resolve() != tasks_dir.resolve():
            raise SuiteError("a downloaded task landed outside the cache")
        tasks.append(
            {
                "name": directory.name,
                "version": task_version(directory),
                "digest": digest,
            }
        )
        local_digests[directory.name] = tree_digest(directory)
    whole = metadata.dataset_version_content_hash
    return {
        "ref": ref,
        "content_hash": f"sha256:{whole}" if whole else None,
        "tasks": sorted(tasks, key=lambda t: t["name"]),
        "local_digests": local_digests,
    }


def registry(ref: str, cache: Path = CACHE, fetch: bool = True) -> Suite:
    """A registry suite, from the cache or downloaded into it."""
    match = REGISTRY.fullmatch(ref)
    if match is None:
        raise SuiteError(f"{ref!r} is not a registry reference (org/name@ref)")
    if not PINNED.fullmatch(match["ref"]):
        raise SuiteError(
            f"{ref}: pin a revision number or a sha256 digest, not {match['ref']!r}, "
            "so the tasks cannot change behind the name"
        )
    directory = cache_dir(ref, cache)
    cached = _read_cached(directory, ref)
    if cached is not None:
        return cached
    if not fetch:
        raise SuiteError(f"{ref} is not downloaded; run suites.py fetch {ref}")
    directory.parent.mkdir(parents=True, exist_ok=True)
    # One fetch per reference at a time: a second process waits, then reuses
    # the install the first one published instead of replacing it.
    lock = directory.parent / f".{directory.name}.lock"
    with lock.open("w") as handle:
        fcntl.flock(handle, fcntl.LOCK_EX)
        cached = _read_cached(directory, ref)
        if cached is not None:
            return cached
        staging = Path(tempfile.mkdtemp(prefix=".partial-", dir=directory.parent))
        try:
            document = asyncio.run(_download(ref, staging / "tasks"))
            (staging / "manifest.json").write_text(
                json.dumps(document, indent=2) + "\n"
            )
            shutil.rmtree(directory, ignore_errors=True)
            os.replace(staging, directory)
        finally:
            shutil.rmtree(staging, ignore_errors=True)
    suite = _read_cached(directory, ref)
    assert suite is not None
    return suite


def resolve(spec: str | Path, cache: Path = CACHE, fetch: bool = True) -> Suite:
    """``realrepo``, a directory of tasks, or a registry reference."""
    spec = str(spec)
    if spec == LOCAL:
        return local()
    if is_registry(spec) and not Path(spec).exists():
        return registry(spec, cache, fetch)
    return local(Path(spec))


def select(
    suite: Suite, only: list[str] | None = None, limit: int | None = None
) -> list[str]:
    """Task names in name order, narrowed by ``only`` and then ``limit``.
    A name the suite lacks is an error, not a silent empty run."""
    names = sorted(suite.names)
    if only:
        unknown = sorted(set(only) - suite.names)
        if unknown:
            raise SuiteError(f"{suite.name} has no task named {', '.join(unknown)}")
        names = [n for n in names if n in set(only)]
    if limit is not None:
        if limit < 1:
            raise SuiteError("--limit must be at least 1")
        names = names[:limit]
    return names


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="command", required=True)
    for name, help_ in (
        ("fetch", "download a registry suite into the cache and list its tasks"),
        ("manifest", "print the manifest a run records"),
    ):
        p = sub.add_parser(name, help=help_)
        p.add_argument("suite", help="realrepo, a tasks directory or org/name@ref")
    args = parser.parse_args(argv)
    try:
        suite = resolve(args.suite)
    except SuiteError as error:
        print(f"suite: {error}", file=sys.stderr)
        return 1
    if args.command == "manifest":
        print(json.dumps(suite.manifest(), indent=2))
    else:
        print(f"{suite.name}: {len(suite.tasks)} tasks in {suite.root.name}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
