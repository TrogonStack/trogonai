"""Starter inputs for a new repository check."""

from pathlib import Path

from evidence import artifact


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
