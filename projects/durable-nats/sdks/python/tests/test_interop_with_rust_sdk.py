"""Interop test 3: Python SDK writes, Rust CLI (durable-nats binary) reads.

Proves that a promise created via the Python SDK is immediately visible to
the durable-nats Rust binary (which uses the same raw NATS wire format).

Requires DURABLE_NATS_E2E=1 to run, a Docker daemon, and the durable-nats
binary. Run with:
    DURABLE_NATS_E2E=1 uv run pytest tests/test_interop_with_rust_sdk.py
"""

from __future__ import annotations

import json
import subprocess
import time

import pytest

from tests._timeouts import HANG_DEADLINE
from tests.live_harness import _E2E_ENABLED, _SKIP_MSG

pytestmark = pytest.mark.asyncio


@pytest.mark.skipif(not _E2E_ENABLED, reason=_SKIP_MSG)
async def test_python_sdk_write_rust_cli_reads(live_engine):
    """Python SDK creates a promise; Rust CLI reads it back.

    This exercises cross-language wire format compatibility: the Python SDK
    serialises the NATS envelope, the Rust binary deserialises it and confirms
    the stored promise.
    """
    from durable_nats_sdk.client import Client

    group = "interop-py"
    promise_id = f"py-interop-1-{int(time.time() * 1000)}"

    async with await Client.connect(
        live_engine.nats_url, live_engine.http_url, group=group
    ) as r:
        promise = await r.promises.create(promise_id, param={"x": 1})
        assert promise.id == promise_id, f"expected id={promise_id}, got {promise.id}"
        assert promise.is_pending, f"newly created promise should be pending, got {promise.state}"

    result = subprocess.run(
        [
            str(live_engine.binary),
            "promises",
            "get",
            promise_id,
            "--nats-url",
            live_engine.nats_url,
            "--origin",
            group,
        ],
        capture_output=True,
        text=True,
        timeout=HANG_DEADLINE,
    )

    assert result.returncode == 0, (
        f"CLI `promises get` failed (exit {result.returncode}):\n"
        f"stdout: {result.stdout}\n"
        f"stderr: {result.stderr}"
    )

    cli_output = json.loads(result.stdout)

    returned_id = cli_output["data"]["promise"]["id"]
    assert returned_id == promise_id, (
        f"CLI read id mismatch: got {returned_id}, want {promise_id}"
    )

    state = cli_output["data"]["promise"]["state"]
    assert state == "pending", (
        f"newly created promise should be pending; got {state}"
    )
