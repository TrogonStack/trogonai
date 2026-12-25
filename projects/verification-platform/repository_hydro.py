"""Generate a standalone Hydro check against a pinned Scheduler revision."""

import tomllib
from pathlib import Path

from evidence import artifact
from repository_inputs import HYDRO

_EXAMPLE = Path(__file__).resolve().parent / "examples/repository/hydro"


def _consumer_lock(manifest: bytes) -> bytes:
    # The owner's three local workspace crates come from Git in a consumer.
    # Keep the same dependency graph, versions and checksums as the owner.
    dependencies = tomllib.loads(manifest.decode())["dev-dependencies"]
    lock = artifact(HYDRO / "Cargo.lock").decode()
    for package in tomllib.loads(lock)["package"]:
        if "source" in package or package["name"] == "trogonai-hydro-verification":
            continue
        name, version = package["name"], package["version"]
        dependency = dependencies.get(name)
        header = f'[[package]]\nname = "{name}"\nversion = "{version}"\n'
        if not dependency or "git" not in dependency or lock.count(header) != 1:
            raise ValueError("Update the Hydro starter for the current workspace lock")
        revision = dependency["rev"]
        source = f"git+{dependency['git']}?rev={revision}#{revision}"
        lock = lock.replace(header, header + f'source = "{source}"\n')
    return lock.encode()


def starter() -> tuple[dict, dict[Path, bytes]]:
    folder = Path("verification/hydro")
    manifest = artifact(_EXAMPLE / "Cargo.toml.in")
    spec = {
        "id": "scheduler-interleavings",
        "objective": "A removed schedule stays deleted across all six orderings of two clients",
        "method": "hydro",
        "manifest": str(folder / "Cargo.toml"),
        "target": "removal",
        "tests": ["removal_stays_terminal"],
        "controls": ["resurrection_is_detected"],
        "expected_executions": {
            "removal_stays_terminal": 6,
            "resurrection_is_detected": 6,
        },
    }
    return spec, {
        folder / "Cargo.toml": manifest,
        folder / "Cargo.lock": _consumer_lock(manifest),
        folder / "build.rs": artifact(HYDRO / "build.rs"),
        folder / "src/lib.rs": artifact(HYDRO / "src/lib.rs"),
        folder / "tests/removal.rs": artifact(_EXAMPLE / "removal.rs"),
    }
