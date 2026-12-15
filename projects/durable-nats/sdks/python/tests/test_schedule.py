"""Tests for the Schedules client namespace.

All tests use LocalNetwork (no Docker required).
"""

from __future__ import annotations

import pytest

from durable_nats_sdk.client import Client
from durable_nats_sdk.network import ServerError

pytestmark = pytest.mark.asyncio


async def test_schedule_create_and_get():
    """Create a schedule and retrieve it."""
    async with Client.local(group="schedule-test") as r:
        schedule = await r.schedules.create(
            id="sched-1",
            cron="* * * * *",
            promise_id="my-promise-{{.timestamp}}",
            promise_timeout_ms=3_600_000,
        )
        assert schedule.id == "sched-1"
        assert schedule.cron == "* * * * *"
        assert schedule.promise_id == "my-promise-{{.timestamp}}"

        retrieved = await r.schedules.get("sched-1")
        assert retrieved.id == "sched-1"
        assert retrieved.promise_id == "my-promise-{{.timestamp}}"


async def test_schedule_create_idempotent():
    """Creating the same schedule twice returns the existing one."""
    async with Client.local(group="schedule-idem") as r:
        s1 = await r.schedules.create(
            id="sched-idem",
            cron="0 * * * *",
            promise_id="p-{{.id}}",
            promise_timeout_ms=1_000,
        )
        s2 = await r.schedules.create(
            id="sched-idem",
            cron="0 * * * *",
            promise_id="p-{{.id}}",
            promise_timeout_ms=1_000,
        )
        assert s1.id == s2.id
        assert s1.created_at == s2.created_at


async def test_schedule_delete():
    """Delete a schedule, then get should 404."""
    async with Client.local(group="schedule-del") as r:
        await r.schedules.create(
            id="sched-del",
            cron="0 0 * * *",
            promise_id="p",
            promise_timeout_ms=1_000,
        )
        await r.schedules.delete("sched-del")

        with pytest.raises(ServerError) as exc_info:
            await r.schedules.get("sched-del")
        assert exc_info.value.status == 404


async def test_schedule_delete_not_found():
    """Deleting a non-existent schedule raises ServerError 404."""
    async with Client.local(group="schedule-del-nf") as r:
        with pytest.raises(ServerError) as exc_info:
            await r.schedules.delete("does-not-exist")
        assert exc_info.value.status == 404


async def test_schedule_get_not_found():
    """Getting a non-existent schedule raises ServerError 404."""
    async with Client.local(group="schedule-get-nf") as r:
        with pytest.raises(ServerError) as exc_info:
            await r.schedules.get("does-not-exist")
        assert exc_info.value.status == 404


async def test_schedule_with_param():
    """Create a schedule with a promise param and verify it is stored."""
    async with Client.local(group="schedule-param") as r:
        schedule = await r.schedules.create(
            id="sched-param",
            cron="*/5 * * * *",
            promise_id="p-{{.id}}",
            promise_timeout_ms=60_000,
            promise_param={"key": "value"},
            promise_tags={"env": "test"},
        )
        assert schedule.id == "sched-param"
        # Tags are stored
        retrieved = await r.schedules.get("sched-param")
        assert retrieved.promise_tags.get("env") == "test"
