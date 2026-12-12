"""Live engine coverage for optional settlement and attempt metadata."""

from __future__ import annotations

import time

import pytest

from durable_nats_sdk.client import Client
from durable_nats_sdk.durable import _make_envelope
from durable_nats_sdk.network import network_now_ms
from durable_nats_sdk.wire import Task
from tests.live_harness import _E2E_ENABLED, _SKIP_MSG, live_engine

pytestmark = pytest.mark.asyncio


@pytest.mark.skipif(not _E2E_ENABLED, reason=_SKIP_MSG)
async def test_live_engine_exposes_record_metadata_through_the_client(
    live_engine,
) -> None:
    group = f"record-metadata-{time.time_ns()}"
    async with await Client.connect(
        live_engine.nats_url,
        live_engine.http_url,
        group=group,
    ) as client:
        info = await client.engine_info()
        assert info.capabilities >= {
            "promise.settlement_sequence.v1",
            "task.attempt.v1",
        }

        first_id = f"{group}-first"
        second_id = f"{group}-second"
        await client.promises.create(first_id, param={"order": 1})
        await client.promises.create(second_id, param={"order": 2})

        second = await client.promises.resolve(second_id, value={"done": True})
        first = await client.promises.resolve(first_id, value={"done": True})
        fetched = await client.promises.get(first_id)

        assert second.settlement_seq == 1
        assert first.settlement_seq == 2
        assert fetched.settlement_seq == 2

        task_id = f"{group}-task"
        created_response = await client._network.send(
            _make_envelope(
                "task.create",
                {
                    "pid": "record-metadata-live",
                    "ttl": 30_000,
                    "action": {
                        "id": task_id,
                        "timeoutAt": network_now_ms(client._network) + 60_000,
                        "param": {},
                        "tags": {"workflow:target": client.worker_address},
                    },
                },
            )
        )
        created_task = created_response.data["task"]
        assert created_task["attempt"] == 1
        assert Task.model_validate(created_task).attempt == 1

        released_response = await client._network.send(
            _make_envelope(
                "task.release",
                {"id": task_id, "version": created_task["version"]},
            )
        )
        assert released_response.head.status == 200

        acquired_response = await client._network.send(
            _make_envelope(
                "task.acquire",
                {
                    "id": task_id,
                    "version": created_task["version"],
                    "pid": "record-metadata-live",
                    "ttl": 30_000,
                },
            )
        )
        acquired_task = acquired_response.data["task"]
        assert acquired_task["attempt"] == 2
        assert Task.model_validate(acquired_task).attempt == 2

        task_response = await client._network.send(
            _make_envelope("task.get", {"id": task_id})
        )
        assert Task.model_validate(task_response.data["task"]).attempt == 2
