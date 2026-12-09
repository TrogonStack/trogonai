"""Repo-owned entry point: register the seam, then use OpenEnv normally.

Usage:
    python -m trogonai_harbor harbor rollout --harness trogonai-agent ...
    python -m trogonai_harbor harbor serve --harness trogonai-agent ...
"""

from __future__ import annotations

import sys
from typing import Any

from .seam import register


async def run_rollout(**kwargs: Any) -> Any:
    """Programmatic entry point mirroring ``openenv.harbor.rollout.run_rollout``."""
    register()
    from openenv.harbor.rollout import run_rollout as openenv_run_rollout

    return await openenv_run_rollout(**kwargs)


def main(argv: list[str] | None = None) -> None:
    register()
    from openenv.cli.__main__ import main as openenv_main

    args = sys.argv[1:] if argv is None else argv
    sys.argv = ["openenv", *args]
    openenv_main()
