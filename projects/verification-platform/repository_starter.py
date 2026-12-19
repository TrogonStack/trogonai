"""Starter inputs for a new repository check."""

from pathlib import Path

from evidence import artifact


def lean() -> tuple[dict, dict[Path, bytes]]:
    sample = {
        "id": "removal",
        "method": "lean",
        "objective": "A deleted schedule cannot resume",
        "file": "verification/Removal.lean",
        "theorems": ["removalPreventsResume", "pausedAllowsResume"],
        "statements": {
            "removalPreventsResume": "canResume Schedule.deleted = false",
            "pausedAllowsResume": "∀ (s : Schedule), s = Schedule.paused → canResume s = true",
        },
        "control": "verification/BrokenRemoval.lean",
    }
    return sample, {
        Path(name): artifact(Path(__file__).resolve().parent / "examples/repository" / Path(name).name)
        for name in (sample["file"], sample["control"])
    }


def tlc() -> tuple[dict, dict[Path, bytes]]:
    source = Path(__file__).resolve().parent / "examples/repository/tlc"
    folder = Path("verification/tlc")
    spec = {
        "id": "journal",
        "objective": "One delayed command and up to two retries append at most once to an empty journal",
        "method": "tlc",
        "file": str(folder / "Guarded.cfg"),
        "control": str(folder / "RefreshGuard.cfg"),
        "violation": "AtMostOnce",
    }
    files = {
        folder / name: artifact(source / name)
        for name in ("RetryGuard.tla", "Guarded.cfg", "RefreshGuard.cfg")
    }
    return spec, files
