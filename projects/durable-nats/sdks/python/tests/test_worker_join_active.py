"""Regression coverage for joining finished worker deliveries."""

from __future__ import annotations

import os
import subprocess
import sys
import textwrap
from pathlib import Path
from tests._timeouts import HANG_DEADLINE


def test_join_active_yields_so_finished_deliveries_leave_the_active_set() -> None:
    # gather() completes synchronously for already-finished children, so the
    # join loop must yield before its done callbacks can drain the set.
    child = textwrap.dedent(
        """
        import asyncio
        from durable_nats_sdk.worker import Worker

        async def main():
            worker = object.__new__(Worker)
            worker._active_tasks = set()
            worker._stop_requested = False
            loop = asyncio.get_running_loop()
            finished = loop.create_future()
            finished.set_result(None)
            worker._active_tasks.add(finished)
            finished.add_done_callback(worker._on_active_task_done)
            await worker._join_active()
            print("JOIN_RETURNED")

        asyncio.run(main())
        """
    )
    source = Path(__file__).resolve().parents[1] / "src"
    env = os.environ.copy()
    env["PYTHONPATH"] = os.pathsep.join(
        filter(None, (str(source), env.get("PYTHONPATH")))
    )
    completed = subprocess.run(
        [sys.executable, "-c", child],
        env=env,
        capture_output=True,
        text=True,
        timeout=HANG_DEADLINE,
    )
    assert completed.returncode == 0, completed.stderr
    assert "JOIN_RETURNED" in completed.stdout
