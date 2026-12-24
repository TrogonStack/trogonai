"""Resume-safe protected compensation begin."""

from __future__ import annotations

from typing import Any

import durable_nats_sdk.compensation as comp
import pytest
from durable_nats_sdk.client import Client
from durable_nats_sdk.durable import CoroutineEngine, TaskLease, _make_envelope
from durable_nats_sdk.effects import CompensationEffect
from durable_nats_sdk.errors import AuthenticationFailed, ServerError
from tests.test_payload_protection_compensation import (
    ORIGIN,
    SENTINEL,
    _config,
    _release,
    _seed_task,
    _tamper_ciphertext,
)

pytestmark = pytest.mark.asyncio


def _effect(
    run_id: str,
    failure_child_id: str | None,
    *,
    failure: Any = None,
) -> CompensationEffect:
    action = comp.ResolvedCompensationAction(
        action_key="release",
        target_child_id=f"{run_id}/0",
        run=_release,
        action_id="action",
    )
    return CompensationEffect(
        run_id=run_id,
        actions=(action,),
        failure=ValueError(SENTINEL) if failure is None else failure,
        failure_child_id=failure_child_id,
    )


async def _acquire(client: Client, run_id: str, version: int) -> int:
    response = await client._network.send(
        _make_envelope(
            "task.acquire",
            {
                "id": run_id,
                "version": version,
                "pid": "pid",
                "ttl": 30_000,
            },
        )
    )
    return int(response.data["task"]["version"])


def _engine(client: Client, run_id: str, version: int) -> CoroutineEngine:
    return CoroutineEngine(
        client._network,
        client._codec,
        {"release": _release},
        run_id,
        "pid",
        lease=TaskLease(run_id, version),
    )


async def test_resumed_attempt_reuses_stored_child_failure() -> None:
    async with Client.local(group=ORIGIN, payload_protection=_config()) as client:
        run_id = "run-resume-child"
        child_id = f"{run_id}/1"
        _seed_task(client, run_id, "workflow", [])
        assert await _acquire(client, run_id, 0) == 1
        await client.promises.create(child_id)
        await client.promises.reject(child_id, ValueError(SENTINEL))
        effect = _effect(run_id, child_id)

        await _engine(client, run_id, 1)._dispatch_compensation(effect)
        stored = (await client.compensations.get(run_id)).record.original_failure
        assert stored.child_id == child_id

        await _engine(client, run_id, 2)._dispatch_compensation(effect)

        current = (await client.compensations.get(run_id)).record.original_failure
        assert current.child_id == stored.child_id
        assert current.value == stored.value
        decoded = client._codec.decode(
            current.value,
            promise_id=run_id,
            field="value",
            outcome="rejected",
        )
        assert decoded["message"] == SENTINEL


async def test_resumed_attempt_reuses_stored_workflow_failure_on_fallback() -> None:
    async with Client.local(group=ORIGIN, payload_protection=_config()) as client:
        run_id = "run-resume-fallback"
        _seed_task(client, run_id, "workflow", [])
        assert await _acquire(client, run_id, 0) == 1
        effect = _effect(run_id, None)

        await _engine(client, run_id, 1)._dispatch_compensation(effect)
        stored = (await client.compensations.get(run_id)).record.original_failure
        assert stored.child_id is None

        await _engine(client, run_id, 2)._dispatch_compensation(effect)

        current = (await client.compensations.get(run_id)).record.original_failure
        assert current.child_id == stored.child_id
        assert current.value == stored.value


async def test_resumed_attempt_propagates_non_not_found_read_error() -> None:
    async with Client.local(group=ORIGIN, payload_protection=_config()) as client:
        run_id = "run-resume-read-error"
        _seed_task(client, run_id, "workflow", [])
        assert await _acquire(client, run_id, 0) == 1
        effect = _effect(run_id, None)
        await _engine(client, run_id, 1)._dispatch_compensation(effect)

        network = client._network
        original_send = network.send
        read_failure = ServerError(500, "compensation.get", {})
        begin_calls = 0

        async def failing_send(envelope: Any) -> Any:
            nonlocal begin_calls
            if envelope.kind == "compensation.get":
                raise read_failure
            if envelope.kind == "compensation.begin":
                begin_calls += 1
            return await original_send(envelope)

        network.send = failing_send  # type: ignore[method-assign]
        try:
            with pytest.raises(ServerError) as caught:
                await _engine(client, run_id, 2)._dispatch_compensation(effect)
            assert caught.value is read_failure
            assert begin_calls == 0
        finally:
            network.send = original_send  # type: ignore[method-assign]


async def test_resumed_attempt_authenticates_reused_failure_for_root() -> None:
    async with Client.local(group=ORIGIN, payload_protection=_config()) as client:
        run_id = "run-resume-auth"
        _seed_task(client, run_id, "workflow", [])
        assert await _acquire(client, run_id, 0) == 1
        effect = _effect(run_id, None)
        await _engine(client, run_id, 1)._dispatch_compensation(effect)
        stored = client._network._compensations[run_id]["originalFailure"]["value"]
        client._network._compensations[run_id]["originalFailure"]["value"] = (
            _tamper_ciphertext(comp.Value.model_validate(stored))
        )

        with pytest.raises(AuthenticationFailed):
            await _engine(client, run_id, 2)._dispatch_compensation(effect)
