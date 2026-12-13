"""Run an eval driver inside `mise run harness:sealed`.

Its agents run shell commands, and a fresh HOME does not keep them from the
developer's SSH keys: ssh finds ~/.ssh through the password database.
"""

from __future__ import annotations

import json
import os
from pathlib import Path
import sys
from typing import Iterable

SEALED = Path(__file__).resolve().parents[2] / ".config/mise/tasks/harness/sealed"


def enter(pass_env: Iterable[str] = (), settings: Path | None = None) -> Path | None:
    """Re-execute the calling driver inside the seal, so call it before any work.

    Of `pass_env` and the key variable `settings` names, those that are set cross
    over. Returns where to read `settings`: a copy when the seal masks it.
    """
    if "HARNESS_SEALED" not in os.environ:
        names = list(pass_env)
        # Drivers run their agents in workspaces of their own, not the launch directory.
        argv = [sys.executable, str(SEALED), "--no-workspace-mcp"]
        if settings:
            argv += ["--settings", str(settings)]
            try:
                document = json.loads(settings.read_text())
                names.append(document["providers"][document["provider"]]["auth"]["env"])
            except (OSError, ValueError, KeyError, TypeError):
                pass  # No key to hand over; the driver reports a bad profile.
        for name in names:
            if name in os.environ:
                argv += ["--pass-env", name]
        sys.stdout.flush()
        os.execv(sys.executable, [*argv, "--", sys.executable, "-B", *sys.argv])
    if settings:
        try:
            settings.read_bytes()
        except OSError:
            return Path(os.environ["TROGONAI_AGENT_HOME"]) / "settings.json"
    return settings


def rustup_env() -> list[str]:
    """The variables that let `rustup` find its toolchains under the sealed HOME."""
    os.environ.setdefault("RUSTUP_HOME", str(Path.home() / ".rustup"))
    return ["RUSTUP_HOME", "RUSTUP_TOOLCHAIN"]
