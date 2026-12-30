"""Generate a standalone Hydro check against a pinned Scheduler revision."""

from pathlib import Path

from evidence import artifact
from repository_inputs import HYDRO

# Cargo.lock resolves the revision Cargo.toml.in pins, so the two change together.
_EXAMPLE = Path(__file__).resolve().parent / "examples/repository/hydro"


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
        folder / "Cargo.lock": artifact(_EXAMPLE / "Cargo.lock"),
        folder / "build.rs": artifact(HYDRO / "build.rs"),
        folder / "src/lib.rs": artifact(HYDRO / "src/lib.rs"),
        folder / "tests/removal.rs": artifact(_EXAMPLE / "removal.rs"),
    }
