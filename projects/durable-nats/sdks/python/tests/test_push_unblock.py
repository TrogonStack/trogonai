"""Tests for the hybrid listener + poll strategy in Handle.result().

Handle.result() runs a push listener and a polling loop concurrently.
The first to deliver a settled promise wins; the other is cancelled.
This means a missing unblock push never hangs -- the poll completes the await.
"""

from __future__ import annotations

import asyncio

import pytest

from durable_nats_sdk.client import Client
from durable_nats_sdk.local_network import _LocalSub
from tests._timeouts import HANG_DEADLINE

pytestmark = pytest.mark.asyncio


async def test_push_unblock_local_network():
    """Handle.result() resolves via the push path on LocalNetwork."""
    async with Client.local(group="push-test") as r:
        promise_id = "push-unblock-1"
        await r.promises.create(promise_id, param={"x": 1})
        handle = r.promises.handle(promise_id)

        async def _resolve_after_delay() -> None:
            await asyncio.sleep(0.05)
            await r.promises.resolve(promise_id, value=42)

        resolve_task = asyncio.create_task(_resolve_after_delay())
        result = await asyncio.wait_for(handle.result(), timeout=HANG_DEADLINE)
        await resolve_task

        assert result == 42


async def test_push_unblock_already_settled():
    """If the promise is already settled, the push path delivers it immediately."""
    async with Client.local(group="push-settled") as r:
        promise_id = "push-settled-1"
        await r.promises.create(promise_id, param=None)
        await r.promises.resolve(promise_id, value="done")

        handle = r.promises.handle(promise_id)
        result = await asyncio.wait_for(handle.result(), timeout=HANG_DEADLINE)
        assert result == "done"


async def test_push_unblock_rejected_promise_raises():
    """Rejected promise causes Handle.result() to raise ValueError via push path."""
    async with Client.local(group="push-reject") as r:
        promise_id = "push-reject-1"
        await r.promises.create(promise_id)
        handle = r.promises.handle(promise_id)

        async def _reject_after_delay() -> None:
            await asyncio.sleep(0.05)
            await r.promises.reject(promise_id, reason="something went wrong")

        reject_task = asyncio.create_task(_reject_after_delay())
        with pytest.raises(ValueError, match="promise rejected"):
            await asyncio.wait_for(handle.result(), timeout=HANG_DEADLINE)
        await reject_task


async def test_reregister_loop_fires_at_short_interval():
    """The re-registration loop fires at least once within the injected interval.

    We inject a 0.1-second re-registration interval and verify that
    promise.register_listener is sent more than once (initial + at least one
    re-registration).
    """
    async with Client.local(group="rereg-test") as r:
        promise_id = "rereg-1"
        await r.promises.create(promise_id, tags={"workflow:external": "true"})

        network = r._network
        register_listener_count = 0
        original_send = network.send

        async def counting_send(envelope):
            nonlocal register_listener_count
            if envelope.kind == "promise.register_listener":
                register_listener_count += 1
            return await original_send(envelope)

        network.send = counting_send

        # Use a 0.1 s re-registration interval so we don't have to wait 60 s
        handle = r.promises.handle(promise_id, reregister_interval=0.1)

        async def _resolve_after_delay() -> None:
            # Let the loop fire at least once before resolving
            await asyncio.sleep(0.35)
            await r.promises.resolve(promise_id, value="rereg-ok")

        resolve_task = asyncio.create_task(_resolve_after_delay())
        result = await asyncio.wait_for(handle.result(), timeout=HANG_DEADLINE)
        await resolve_task

        assert result == "rereg-ok"
        # Initial send + at least one re-registration
        assert register_listener_count >= 2, (
            f"Expected >= 2 register_listener calls, got {register_listener_count}"
        )


async def test_poll_wins_when_unblock_suppressed():
    """result() must return via polling when the push listener never receives an unblock.

    We wrap subscribe so the returned subscription silently drops all messages,
    simulating a lost fire-and-forget unblock. The polling loop must settle the
    await within the timeout.
    """
    async with Client.local(group="poll-backstop") as r:
        promise_id = "poll-backstop-1"
        await r.promises.create(promise_id, param=None)
        handle = r.promises.handle(promise_id, reregister_interval=60.0)

        network = r._network
        original_subscribe = network.subscribe

        async def _silent_subscribe(subject, queue_group=None):
            sub = _LocalSub()
            # Never deliver any message -- immediately close the queue so
            # messages pushed to the real subscription are silently dropped.
            # We return a fresh closed-channel sub rather than the real one.
            sub_real = await original_subscribe(subject, queue_group)
            # Drain any queued messages and never forward new ones.
            sub_real._closed = True
            return sub

        network.subscribe = _silent_subscribe

        async def _resolve_after_delay() -> None:
            await asyncio.sleep(0.1)
            await r.promises.resolve(promise_id, value="from-poll")

        resolve_task = asyncio.create_task(_resolve_after_delay())
        result = await asyncio.wait_for(handle.result(), timeout=HANG_DEADLINE)
        await resolve_task

        assert result == "from-poll"
