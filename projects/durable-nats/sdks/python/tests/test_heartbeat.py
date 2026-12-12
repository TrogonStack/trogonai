"""Tests for the heartbeat loop.

The heartbeat loop must send task.heartbeat at least once within TTL/2 ms.
Uses LocalNetwork (no Docker required).
"""

from __future__ import annotations

import asyncio
import time

import pytest

from durable_nats_sdk.local_network import LocalNetwork
from durable_nats_sdk.worker import _heartbeat_loop, _make_envelope

pytestmark = pytest.mark.asyncio


async def test_heartbeat_sends_within_interval():
    """Heartbeat must fire at least once within TTL/2 ms."""
    network = LocalNetwork()
    heartbeat_count = 0

    # Patch the network.send to count heartbeats
    original_send = network.send

    async def patched_send(envelope):
        nonlocal heartbeat_count
        if envelope.kind == "task.heartbeat":
            heartbeat_count += 1
        return await original_send(envelope)

    network.send = patched_send

    ttl_ms = 200  # 200ms TTL -> heartbeat every 100ms

    task = asyncio.create_task(
        _heartbeat_loop(network, "test-pid", "hb-task", version=1, ttl_ms=ttl_ms)
    )

    # Wait for 1.5x the interval to ensure at least one heartbeat fires
    await asyncio.sleep(ttl_ms / 1000 * 1.5)
    task.cancel()
    try:
        await task
    except asyncio.CancelledError:
        pass

    assert heartbeat_count >= 1, f"Expected at least 1 heartbeat, got {heartbeat_count}"


async def test_heartbeat_fires_multiple_times():
    """Heartbeat fires multiple times over a longer duration."""
    network = LocalNetwork()
    heartbeat_count = 0

    original_send = network.send

    async def patched_send(envelope):
        nonlocal heartbeat_count
        if envelope.kind == "task.heartbeat":
            heartbeat_count += 1
        return await original_send(envelope)

    network.send = patched_send

    ttl_ms = 100  # 100ms -> heartbeat every 50ms
    wait_s = 0.35  # wait long enough for ~6 heartbeats

    task = asyncio.create_task(
        _heartbeat_loop(network, "pid-2", "hb-task-2", version=0, ttl_ms=ttl_ms)
    )

    await asyncio.sleep(wait_s)
    task.cancel()
    try:
        await task
    except asyncio.CancelledError:
        pass

    assert heartbeat_count >= 3, f"Expected at least 3 heartbeats, got {heartbeat_count}"


async def test_heartbeat_cancelled_cleanly():
    """Heartbeat task can be cancelled without raising."""
    network = LocalNetwork()

    task = asyncio.create_task(
        _heartbeat_loop(network, "pid-c", "hb-cancel", version=0, ttl_ms=30_000)
    )

    await asyncio.sleep(0.01)
    task.cancel()
    # Should not raise
    try:
        await task
    except asyncio.CancelledError:
        pass


async def test_heartbeat_continues_on_network_error():
    """Heartbeat loop continues even if individual sends fail."""
    network = LocalNetwork()
    heartbeat_count = 0
    error_count = 0

    from durable_nats_sdk.network import ServerError

    original_send = network.send
    call_num = 0

    async def patched_send(envelope):
        nonlocal heartbeat_count, error_count, call_num
        if envelope.kind == "task.heartbeat":
            heartbeat_count += 1
            call_num += 1
            # Fail every other heartbeat
            if call_num % 2 == 0:
                error_count += 1
                raise ServerError(500, "task.heartbeat", {"error": "simulated"})
        return await original_send(envelope)

    network.send = patched_send

    ttl_ms = 100
    task = asyncio.create_task(
        _heartbeat_loop(network, "pid-err", "hb-err", version=0, ttl_ms=ttl_ms)
    )

    await asyncio.sleep(0.4)
    task.cancel()
    try:
        await task
    except asyncio.CancelledError:
        pass

    # Loop continued despite errors
    assert heartbeat_count >= 2
    assert error_count >= 1
