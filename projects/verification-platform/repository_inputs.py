"""Portable input digests for checks on a private, committed source snapshot."""

import hashlib
import os
import re
import sys
import tomllib
from dataclasses import dataclass
from pathlib import Path

import evidence as ev
from repository_project import git

TLC = ev.ROOT / ".config/mise/tasks/tla/check"
HYDRO = ev.ROOT / "projects/hydro-verification"
MODULE = re.compile(r"[a-zA-Z_][a-zA-Z_0-9]*\.tla")


LEAN_FLAGS = ("--json", "-DwarningAsError=true")
HYDRO_FLAGS = ("--locked",)
HYDRO_TEST_FLAGS = ("--show-output", "--exact")


def environment():
    return {
        key: os.environ[key]
        for key in (
            "HOME",
            "PATH",
            "TMPDIR",
            "CARGO_HOME",
            "RUSTUP_HOME",
            "XDG_CACHE_HOME",
        )
        if key in os.environ
    }


def local_context(spec):
    """Keep machine-dependent inputs out of cross-checkout verification packets."""
    method = spec["method"]
    flags = {"lean": LEAN_FLAGS, "tlc": (), "hydro": HYDRO_FLAGS + HYDRO_TEST_FLAGS}
    paths = environment()
    if tmpdir := paths.get("TMPDIR"):
        paths["TMPDIR"] = tmpdir.rstrip(os.sep) or os.sep
    if method != "hydro":
        paths.pop("CARGO_HOME", None)
        paths.pop("RUSTUP_HOME", None)
    return ev.digest(
        ev.encode(
            {
                "schema": 1,
                "check": spec,
                "platform": [sys.platform, os.uname().machine, sys.version_info[:3]],
                "environment": paths,
                "flags": flags[method],
            }
        )
    )


@dataclass(frozen=True)
class Inputs:
    files: dict[str, bytes]
    digests: dict[str, str]
    tools: dict[str, str]
    context: str


def _read(root, name, tracked):
    if tracked is not None and name not in tracked:
        raise ValueError("untracked verification input")
    path = root / name
    if path.resolve() != path:
        raise ValueError(f"expected a regular, unlinked input for {name}")
    return ev.artifact(path)


def _tlc(root, spec, files, tracked):
    models = set()
    for name, outcome in (
        (spec["file"], "pass"),
        (spec["control"], "violation " + spec["violation"]),
    ):
        lines = files[name].decode().split("\n")
        if lines[0] != r"\* expect: " + outcome:
            raise ValueError(f"wrong expectation in {name}")
        folder = Path(name).parent
        modules = sorted((root / folder).glob("*.tla"))
        if len(lines) > 1 and lines[1].startswith(r"\* spec:"):
            model = lines[1].split(":", 1)[1].lstrip(" ")
        elif len(modules) == 1:
            model = modules[0].name
        else:
            raise ValueError("select a TLC model on the second config line")
        if not MODULE.fullmatch(model) or root / folder / model not in modules:
            raise ValueError("invalid or missing TLC model")
        models.add(folder / model)
    if len(models) != 1:
        raise ValueError("both TLC configs must select the same model")
    # Stage every adjacent module. This includes EXTENDS, INSTANCE and local
    # overrides of standard modules without guessing the TLA+ import graph.
    for path in modules:
        if not MODULE.fullmatch(path.name):
            raise ValueError("invalid TLC module name")
        key = str(path.relative_to(root))
        files[key] = _read(root, key, tracked)


def tracked_files(root):
    if not (root / ".git").exists():
        return None
    if git(root, "ls-files", "--others", "--exclude-standard", "-z"):
        raise ValueError("untracked files in verification checkout")
    return set(os.fsdecode(git(root, "ls-files", "--cached", "-z")).split("\0")[:-1])


def hydro_files(root, tracked):
    """Hash and stage the same regular files, excluding ignored worktree output."""
    if tracked is not None:
        folders = {parent for name in tracked for parent in Path(name).parents}
    for folder, dirs, files in os.walk(root, onerror=_unreadable):
        for name in dirs:
            if (Path(folder) / name).is_symlink():
                raise ValueError("linked directory in source snapshot")
        if tracked is not None:
            relative = Path(folder).relative_to(root)
            dirs[:] = [name for name in dirs if relative / name in folders]
            files = [name for name in files if str(relative / name) in tracked]
        dirs.sort()
        for name in sorted(files):
            path = Path(folder) / name
            if path.is_symlink() or not path.is_file():
                raise ValueError("invalid file in source snapshot")
            yield path


def _source_tree(root, tracked):
    # A path dependency, include! or build script can read any tracked file.
    # Keep a bounded receipt even for large workspaces.
    digest = hashlib.sha256()
    for path in hydro_files(root, tracked):
        with path.open("rb") as source:
            content = hashlib.file_digest(source, "sha256").digest()
        digest.update(os.fsencode(path.relative_to(root)) + b"\0")
        digest.update(b"x" if path.stat().st_mode & 0o111 else b"-")
        digest.update(content)
    return digest.hexdigest()


def _unreadable(error):
    raise error


def _hydro(root, spec, files, tracked):
    manifest = spec["manifest"]
    package = tomllib.loads(files[manifest].decode())
    direct = [package.get(k, {}) for k in ("dependencies", "dev-dependencies")]
    if not any(isinstance(d, dict) and "hydro_lang" in d for d in direct):
        raise ValueError("expected a direct hydro_lang dependency")
    folder = Path(manifest).parent
    lock = str(folder / "Cargo.lock")
    files[lock] = _read(root, lock, tracked)
    packages = tomllib.loads(files[lock].decode()).get("package")
    if not isinstance(packages, list) or not any(
        isinstance(p, dict) and p.get("name") == "hydro_lang" for p in packages
    ):
        raise ValueError("expected hydro_lang in the adjacent Cargo.lock")
    if (root / folder / "target").exists():
        raise ValueError("expected a source snapshot without built Cargo output")


def _tools(method):
    tools = {
        "adapter": ev.digest(
            ev.artifact(Path(__file__).with_name("repository_checks.py"))
        ),
        "inventory": ev.digest(ev.artifact(Path(__file__))),
        "runner": ev.digest(ev.artifact(Path(ev.__file__))),
    }
    if method == "lean":
        tools["toolchain"] = ev.TOOLCHAIN
    elif method == "tlc":
        launcher = ev.artifact(TLC)
        tools["launcher"] = ev.digest(launcher)
        tools["toolchain"] = "TLC " + ev.single(
            r"^readonly TLA_TOOLS_VERSION=([0-9.]+)$", launcher.decode()
        )
    else:
        config = ev.artifact(HYDRO / ".config/mise/config.toml")
        tools["launcher"] = ev.digest(config)
        tools["toolchain"] = (
            "rust " + tomllib.loads(config.decode())["tools"]["rust"]["version"]
        )
    return tools


def collect(root: Path, spec: dict) -> Inputs:
    """Read the declared sources and tool pins without launching a producer."""
    method = spec["method"]
    if method not in ("lean", "tlc", "hydro"):
        raise ValueError("unknown verification method")
    tracked = tracked_files(root)
    files = {
        spec[key]: _read(root, spec[key], tracked)
        for key in ("file", "control", "manifest")
        if key in spec
    }
    if method == "lean":
        if any(re.search(rb"\bimport\b", source) for source in files.values()):
            raise ValueError("use standalone Lean sources without imports")
    elif method == "tlc":
        _tlc(root, spec, files, tracked)
    else:
        _hydro(root, spec, files, tracked)
    digests = {key: ev.digest(value) for key, value in files.items()}
    if method == "hydro":
        digests["."] = _source_tree(root, tracked)
    return Inputs(files, digests, _tools(method), local_context(spec))
