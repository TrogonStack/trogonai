"""Regression tests for protected payload edge cases."""

from __future__ import annotations

import asyncio
import json
import time
from typing import Any

import pytest

from durable_nats_sdk.client import Client
from durable_nats_sdk.codec import NO_VALUE
from durable_nats_sdk.durable import (
    CoroutineEngine,
    _promise_create,
    _promise_get,
    _settle_promise,
)
from durable_nats_sdk.effects import SleepEffect
from durable_nats_sdk.errors import UnsupportedEnvelope
from durable_nats_sdk.journal import (
    ARGS_TAG,
    FN_TAG,
    PARENT_TAG,
    TIMER_TAG,
    CallIdentity,
)
from durable_nats_sdk.local_network import LocalNetwork
from durable_nats_sdk.network import worker_subject
from durable_nats_sdk.protection import KeyEntry, PayloadProtection, restore_receipt
from durable_nats_sdk.replay import replay
from durable_nats_sdk.report import Completed, Corrupt, Failed
from durable_nats_sdk.wire import DurablePromise, Value
from durable_nats_sdk.worker import Worker
from tests.test_payload_protection_paths import (
    ORIGIN,
    _codec,
    _config,
    _execute,
    _seed_task,
    _tamper_ciphertext,
)
from tests._timeouts import HANG_DEADLINE


def _key(value: int) -> bytes:
    return bytes([value]) * 32


def _protection_for(
    origin: str,
    *,
    current: str = "k2",
    keys: dict[str, KeyEntry] | None = None,
) -> PayloadProtection:
    entries = keys or {
        "k1": KeyEntry(_key(1), _key(2), read_only=True),
        "k2": KeyEntry(_key(3), _key(4), read_only=False),
    }
    return PayloadProtection({origin: {"current": current, "keys": entries}})


def _promise(
    promise_id: str,
    state: str,
    value: Value,
    *,
    tags: dict[str, str] | None = None,
) -> DurablePromise:
    now = int(time.time() * 1000)
    return DurablePromise(
        id=promise_id,
        state=state,
        param=Value(),
        value=value,
        tags=tags or {},
        timeout_at=now + 3_600_000,
        created_at=now,
    )


def _seed_root(client: Client, root_id: str = "run") -> None:
    codec = client._codec
    param = codec.encode(
        {"func": "workflow", "args": [], "kwargs": {}},
        promise_id=root_id,
        field="param",
    )
    now = int(time.time() * 1000)
    client._network._promises[root_id] = {
        "id": root_id,
        "state": "pending",
        "param": param.model_dump_wire(),
        "value": {},
        "tags": {"workflow:fn": "workflow"},
        "timeoutAt": now + 3_600_000,
        "createdAt": now,
    }


class _BadCause(Exception):
    def __str__(self) -> str:
        raise RuntimeError("stringify-secret")


class _UnreadableCause(Exception):
    @property
    def __cause__(self) -> BaseException | None:
        raise RuntimeError("cause-secret")

    @__cause__.setter
    def __cause__(self, value: BaseException | None) -> None:
        pass


class _ExplodingDict(dict[str, Any]):
    def items(self) -> Any:
        raise RuntimeError("secret-PII")


@pytest.mark.asyncio
async def test_generated_worker_target_with_group_metadata_stays_valid() -> None:
    group = "orders@staging"
    config = _protection_for(group)
    async with Client.local(group=group, payload_protection=config) as client:

        def workflow(ctx: Any) -> str:
            return "ok"

        worker = client.worker()
        worker.register("workflow", workflow)

        await client.workflows.start("run", "workflow", [])

        stored = await client.promises.get("run")
        assert stored.tags["workflow:target"] == client.worker_address
        assert stored.tags["workflow:target"] == f"nats://{client.worker_subject}"
        assert "@" not in stored.tags["workflow:target"]

        await worker._handle_message(_execute("run"))
        assert (await client.promises.get("run")).is_resolved

        with pytest.raises(UnsupportedEnvelope) as caught:
            await client.promises.create(
                "run-userinfo",
                param={"value": 1},
                tags={"workflow:target": "nats://user:pass@workers.orders"},
            )
        assert caught.value.reason == "forbidden_clear_metadata"


@pytest.mark.parametrize(
    ("group", "subject"),
    [
        ("orders@staging", "workers.orders%40staging"),
        ("team:orders/eu?x#y", "workers.team%3Aorders%2Feu%3Fx%23y"),
        ("a b*>", "workers.a%20b%2A%3E"),
        ("a%40b", "workers.a%2540b"),
        ("a+b!$&'(),;_~-=", "workers.a+b!$&'(),;_~-="),
        ("orders.eu", "workers.orders.eu"),
    ],
)
def test_worker_subject_encodes_only_authority_breaking_characters(
    group: str, subject: str
) -> None:
    assert worker_subject(group) == subject


@pytest.mark.asyncio
async def test_race_wait_wakes_for_recorded_branch_error() -> None:
    engine = CoroutineEngine(LocalNetwork(), _codec(), {}, "run", "pid")
    error = UnsupportedEnvelope("invalid_plaintext")

    async def record_error() -> None:
        await asyncio.sleep(0.05)
        engine._race_task_errors.append(error)

    recorder = asyncio.create_task(record_error())
    await asyncio.wait_for(
        engine._wait_for_any_race_branch(["run/0"]), timeout=HANG_DEADLINE
    )
    await recorder
    assert engine._race_task_errors == [error]


@pytest.mark.asyncio
async def test_race_wait_without_branch_error_waits_for_settlement() -> None:
    network = LocalNetwork()
    codec = _codec()
    await _promise_create(network, codec, "run/0", {"value": 1})

    async def settle() -> None:
        await asyncio.sleep(0.05)
        await _settle_promise(network, codec, "run/0", "resolved", "done")

    settler = asyncio.create_task(settle())
    engine = CoroutineEngine(network, codec, {}, "run", "pid")
    await asyncio.wait_for(
        engine._wait_for_any_race_branch(["run/0"]), timeout=HANG_DEADLINE
    )
    await settler
    assert engine._race_task_errors == []


@pytest.mark.asyncio
async def test_restored_key_resumes_run_without_rerunning_completed_child() -> None:
    old_config = _config(
        current="k1",
        keys={
            "k1": KeyEntry(_key(1), _key(2), read_only=False),
            "k2": KeyEntry(_key(3), _key(4), read_only=True),
        },
    )
    missing_config = _config(
        current="k2",
        keys={"k2": KeyEntry(_key(3), _key(4), read_only=False)},
    )
    restored_config = _config(
        current="k2",
        keys={
            "k1": KeyEntry(_key(1), _key(2), read_only=True),
            "k2": KeyEntry(_key(3), _key(4), read_only=False),
        },
    )
    old_codec = _codec(old_config)
    calls: list[int] = []

    def child(ctx: Any) -> str:
        calls.append(1)
        return "child-result"

    def workflow(ctx: Any) -> Any:
        return (yield ctx.step(child))

    async with Client.local(group=ORIGIN, payload_protection=missing_config) as client:
        worker = Worker(
            client._network,
            ORIGIN,
            "worker-b",
            payload_protection=missing_config,
        )
        worker.register("child", child)
        worker.register("workflow", workflow, idempotent=False)
        _seed_task(client, "run", "workflow", [])
        await _promise_create(
            client._network,
            client._codec,
            "run/0",
            {"func": "child", "args": [], "kwargs": {}},
            tags={
                FN_TAG: "child",
                PARENT_TAG: "run",
                ARGS_TAG: client._codec.fingerprint({"args": [], "kwargs": {}}),
            },
        )
        await _settle_promise(
            client._network, old_codec, "run/0", "resolved", "child-result"
        )

        await worker._handle_message(_execute("run"))

        marker = await client.promises.get("run/inflight/0")
        assert marker.is_resolved
        assert worker._parked_tasks == {"run": "key_not_found"}
        assert calls == []

        task = client._network._tasks["run"]
        task["state"] = "pending"
        restored = Worker(
            client._network,
            ORIGIN,
            "worker-c",
            payload_protection=restored_config,
        )
        restored.register("child", child)
        restored.register("workflow", workflow, idempotent=False)
        await restored._handle_message(_execute("run", task["version"]))

        root = await client.promises.get("run")
        assert root.is_resolved
        assert calls == []


@pytest.mark.asyncio
async def test_protected_inline_child_receives_canonical_arguments() -> None:
    seen: list[tuple[Any, Any]] = []
    async with Client.local(group=ORIGIN, payload_protection=_config()) as client:

        def child(ctx: Any, value: Any, *, scale: Any) -> Any:
            seen.append((value, scale))
            return value

        def workflow(ctx: Any) -> Any:
            return (yield ctx.step(child, 2.0, scale=3.0))

        worker = client.worker()
        worker.register("child", child)
        worker.register("workflow", workflow)
        _seed_task(client, "run", "workflow", [])

        await worker._handle_message(_execute("run"))

        assert (await client.promises.get("run")).is_resolved
        assert seen == [(2, 3)]
        assert all(type(value) is int for value in seen[0])


@pytest.mark.asyncio
async def test_protected_detached_child_receives_canonical_arguments() -> None:
    seen: list[Any] = []
    async with Client.local(group=ORIGIN, payload_protection=_config()) as client:

        def child(ctx: Any, value: Any) -> Any:
            seen.append(value)
            return value

        def workflow(ctx: Any) -> Any:
            return (yield ctx.detached(child, 2.0))

        worker = client.worker()
        worker.register("child", child)
        worker.register("workflow", workflow)
        _seed_task(client, "run", "workflow", [])

        await worker._handle_message(_execute("run"))

        for _ in range(100):
            child_promise = await client.promises.get("run/0")
            if child_promise.is_settled:
                break
            await asyncio.sleep(0.01)

        assert child_promise.is_resolved
        assert seen == [2]
        assert type(seen[0]) is int


@pytest.mark.asyncio
async def test_replay_decodes_and_preserves_rejected_timer() -> None:
    config = _config()
    async with Client.local(group=ORIGIN, payload_protection=config) as client:
        _seed_root(client)
        codec = client._codec
        failure = codec.encode_failure(
            RuntimeError("timer-rejected"),
            promise_id="run/0",
            field="value",
        )
        now = int(time.time() * 1000)
        client._network._promises["run/0"] = {
            "id": "run/0",
            "state": "rejected",
            "param": {},
            "value": failure.model_dump_wire(),
            "tags": {TIMER_TAG: "true", PARENT_TAG: "run"},
            "timeoutAt": now + 3_600_000,
            "createdAt": now,
        }

        def workflow(ctx: Any) -> Any:
            yield ctx.sleep(0.01)
            return "unreachable"

        report = await replay(
            client._network,
            {"workflow": workflow},
            "run",
            payload_protection=config,
            origin=ORIGIN,
        )

        assert isinstance(report.outcome, Failed)
        assert "timer-rejected" in report.outcome.error


@pytest.mark.asyncio
async def test_replay_preserves_lifecycle_timer_rejection() -> None:
    config = _config()
    async with Client.local(group=ORIGIN, payload_protection=config) as client:
        _seed_root(client)
        now = int(time.time() * 1000)
        client._network._promises["run/0"] = {
            "id": "run/0",
            "state": "rejected_timedout",
            "param": {},
            "value": {},
            "tags": {TIMER_TAG: "true", PARENT_TAG: "run"},
            "timeoutAt": now + 3_600_000,
            "createdAt": now,
        }

        def workflow(ctx: Any) -> Any:
            yield ctx.sleep(0.01)
            return "unreachable"

        report = await replay(
            client._network,
            {"workflow": workflow},
            "run",
            payload_protection=config,
            origin=ORIGIN,
        )

        assert isinstance(report.outcome, Failed)
        assert "child promise rejected" in report.outcome.error


@pytest.mark.asyncio
async def test_settled_value_rejects_nonempty_timer_resolution() -> None:
    network = LocalNetwork()
    codec = _codec()
    await _promise_create(
        network,
        codec,
        "run/0",
        {"sleep": 0.01},
        tags={TIMER_TAG: "true", PARENT_TAG: "run"},
        timeout_ms=1000,
    )
    await _settle_promise(
        network, codec, "run/0", "resolved", {"unexpected": True}
    )
    stored = await _promise_get(network, "run/0")
    assert stored is not None
    engine = CoroutineEngine(network, codec, {}, "run", "pid")

    with pytest.raises(ValueError, match="timer"):
        await engine._dispatch_sleep(
            SleepEffect("run/0", 0.01), stored, CallIdentity.timer()
        )


@pytest.mark.asyncio
async def test_empty_timer_resolution_still_completes_sleep() -> None:
    network = LocalNetwork()
    codec = _codec()
    await _promise_create(
        network,
        codec,
        "run/0",
        {"sleep": 0.01},
        tags={TIMER_TAG: "true", PARENT_TAG: "run"},
        timeout_ms=1000,
    )
    await _settle_promise(network, codec, "run/0", "resolved", NO_VALUE)
    stored = await _promise_get(network, "run/0")
    assert stored is not None
    engine = CoroutineEngine(network, codec, {}, "run", "pid")

    assert (
        await engine._dispatch_sleep(
            SleepEffect("run/0", 0.01), stored, CallIdentity.timer()
        )
        is None
    )


@pytest.mark.asyncio
async def test_detached_child_failure_encoding_error_settles_child() -> None:
    async with Client.local(group=ORIGIN, payload_protection=_config()) as client:

        def bad_child(ctx: Any) -> None:
            error = RuntimeError("child-failure")
            error.__cause__ = _BadCause()
            raise error

        def workflow(ctx: Any) -> Any:
            return (yield ctx.detached(bad_child))

        worker = client.worker()
        worker.register("bad_child", bad_child)
        worker.register("workflow", workflow)
        _seed_task(client, "run", "workflow", [])

        await worker._handle_message(_execute("run"))

        for _ in range(100):
            child_promise = await client.promises.get("run/0")
            if child_promise.is_settled:
                break
            await asyncio.sleep(0.01)

        assert child_promise.is_rejected
        assert child_promise.value.headers is not None
        assert child_promise.value.headers["workflow:error"] == "protection_failed"
        failure = client._codec.decode(
            child_promise.value,
            promise_id="run/0",
            field="value",
            outcome="rejected",
        )
        rendered = json.dumps(failure)
        assert "stringify-secret" not in rendered
        assert "child-failure" not in rendered


@pytest.mark.parametrize("first_effect", ["step", "detached"])
@pytest.mark.asyncio
async def test_missing_key_after_new_effect_keeps_marker_pending(
    first_effect: str,
) -> None:
    old_codec = _codec(
        _config(
            current="k1",
            keys={
                "k1": KeyEntry(_key(1), _key(2), read_only=False),
                "k2": KeyEntry(_key(3), _key(4), read_only=True),
            },
        )
    )
    missing_config = _config(
        current="k2",
        keys={"k2": KeyEntry(_key(3), _key(4), read_only=False)},
    )

    def child(ctx: Any) -> str:
        return "child-result"

    def workflow(ctx: Any) -> Any:
        if first_effect == "step":
            yield ctx.step(child)
        else:
            yield ctx.detached(child)
        return (yield ctx.step(child))

    async with Client.local(group=ORIGIN, payload_protection=missing_config) as client:
        worker = Worker(
            client._network,
            ORIGIN,
            "worker-b",
            payload_protection=missing_config,
        )
        worker.register("child", child)
        worker.register("workflow", workflow, idempotent=False)
        _seed_task(client, "run", "workflow", [])
        await _promise_create(
            client._network,
            client._codec,
            "run/1",
            {"func": "child", "args": [], "kwargs": {}},
            tags={
                FN_TAG: "child",
                PARENT_TAG: "run",
                ARGS_TAG: client._codec.fingerprint({"args": [], "kwargs": {}}),
            },
        )
        await _settle_promise(
            client._network, old_codec, "run/1", "resolved", "child-result"
        )

        await worker._handle_message(_execute("run"))

        assert worker._parked_tasks == {"run": "key_not_found"}
        marker = await client.promises.get("run/inflight/0")
        assert marker.is_pending


def test_restore_receipt_includes_fingerprint_only_aliases() -> None:
    old_codec = _codec(
        _config(
            current="k1",
            keys={
                "k1": KeyEntry(_key(1), _key(2), read_only=False),
                "k2": KeyEntry(_key(3), _key(4), read_only=True),
            },
        )
    )
    current_codec = _codec()
    param = current_codec.encode(
        {"func": "child", "args": [], "kwargs": {}},
        promise_id="run",
        field="param",
    )
    fingerprint = old_codec.fingerprint({"args": [], "kwargs": {}})

    receipt = restore_receipt(
        ORIGIN,
        [("param", param)],
        tags=[{"workflow:args": fingerprint}],
    )

    entries = {entry["alias"]: entry for entry in receipt["requiredKeys"]}
    assert set(entries) == {"k1", "k2"}
    assert entries["k1"]["purposes"] == ["fingerprint"]
    assert entries["k2"]["purposes"] == ["decrypt", "fingerprint"]


def test_restore_receipt_reads_fingerprints_from_entry_and_single_tags() -> None:
    old_codec = _codec(
        _config(
            current="k1",
            keys={
                "k1": KeyEntry(_key(1), _key(2), read_only=False),
                "k2": KeyEntry(_key(3), _key(4), read_only=True),
            },
        )
    )
    current_codec = _codec()
    param = current_codec.encode(
        {"func": "child", "args": [], "kwargs": {}},
        promise_id="run",
        field="param",
    )
    tags = {"workflow:args": old_codec.fingerprint({"args": [], "kwargs": {}})}

    for receipt in (
        restore_receipt(ORIGIN, [("param", param, tags)]),
        restore_receipt(ORIGIN, [("param", param)], tags=tags),
    ):
        entries = {entry["alias"]: entry for entry in receipt["requiredKeys"]}
        assert entries["k1"]["purposes"] == ["fingerprint"]
        assert entries["k2"]["purposes"] == ["decrypt", "fingerprint"]


@pytest.mark.asyncio
async def test_replay_failure_comparison_error_returns_report() -> None:
    config = _config()
    async with Client.local(group=ORIGIN, payload_protection=config) as client:
        await client.promises.create(
            "run", param={"func": "workflow", "args": [], "kwargs": {}}
        )
        await client.promises.reject("run", RuntimeError("stored-boom"))

        def workflow(ctx: Any) -> None:
            raise _UnreadableCause("live-failure")

        report = await replay(
            client._network,
            {"workflow": workflow},
            "run",
            payload_protection=config,
            origin=ORIGIN,
        )

        assert isinstance(report.outcome, Failed)
        assert report.outcome.matches_stored is False
        assert report.outcome.error == "live-failure"
        assert "cause-secret" not in repr(report)
        assert "cause-secret" not in json.dumps(report.to_dict())


@pytest.mark.asyncio
async def test_replay_invalid_live_result_is_not_corrupt() -> None:
    config = _config()
    async with Client.local(group=ORIGIN, payload_protection=config) as client:
        await client.promises.create(
            "run", param={"func": "workflow", "args": [], "kwargs": {}}
        )
        await _settle_promise(
            client._network, client._codec, "run", "resolved", {"ok": True}
        )

        def workflow(ctx: Any) -> Any:
            return _ExplodingDict()

        report = await replay(
            client._network,
            {"workflow": workflow},
            "run",
            payload_protection=config,
            origin=ORIGIN,
        )

        assert isinstance(report.outcome, Completed)
        assert report.outcome.matches_stored is False
        assert "secret-PII" not in repr(report)
        assert "secret-PII" not in json.dumps(report.to_dict())


@pytest.mark.asyncio
async def test_replay_uncanonicalizable_live_result_is_not_corrupt() -> None:
    config = _config()
    async with Client.local(group=ORIGIN, payload_protection=config) as client:
        await client.promises.create(
            "run", param={"func": "workflow", "args": [], "kwargs": {}}
        )
        await _settle_promise(
            client._network, client._codec, "run", "resolved", {"ok": True}
        )

        def workflow(ctx: Any) -> Any:
            return {1, 2}

        report = await replay(
            client._network,
            {"workflow": workflow},
            "run",
            payload_protection=config,
            origin=ORIGIN,
        )

        assert isinstance(report.outcome, Completed)
        assert report.outcome.matches_stored is False


@pytest.mark.asyncio
async def test_replay_authenticates_rejected_root_when_code_returns() -> None:
    config = _config()
    async with Client.local(group=ORIGIN, payload_protection=config) as client:
        await client.promises.create(
            "run", param={"func": "workflow", "args": [], "kwargs": {}}
        )
        await client.promises.reject("run", RuntimeError("stored-boom"))
        stored = await client.promises.get("run")
        client._network._promises["run"]["value"] = _tamper_ciphertext(
            stored.value
        )

        def workflow(ctx: Any) -> Any:
            return "patched"

        report = await replay(
            client._network,
            {"workflow": workflow},
            "run",
            payload_protection=config,
            origin=ORIGIN,
        )

        assert isinstance(report.outcome, Corrupt)


@pytest.mark.asyncio
async def test_replay_intact_rejected_root_when_code_returns_completes() -> None:
    config = _config()
    async with Client.local(group=ORIGIN, payload_protection=config) as client:
        await client.promises.create(
            "run", param={"func": "workflow", "args": [], "kwargs": {}}
        )
        await client.promises.reject("run", RuntimeError("stored-boom"))

        def workflow(ctx: Any) -> Any:
            return "patched"

        report = await replay(
            client._network,
            {"workflow": workflow},
            "run",
            payload_protection=config,
            origin=ORIGIN,
        )

        assert report.outcome == Completed("patched", None)


@pytest.mark.asyncio
async def test_replay_authenticates_resolved_root_when_code_raises() -> None:
    config = _config()
    async with Client.local(group=ORIGIN, payload_protection=config) as client:
        await client.promises.create(
            "run", param={"func": "workflow", "args": [], "kwargs": {}}
        )
        await _settle_promise(
            client._network, client._codec, "run", "resolved", {"answer": 42}
        )
        stored = await client.promises.get("run")
        client._network._promises["run"]["value"] = _tamper_ciphertext(
            stored.value
        )

        def workflow(ctx: Any) -> Any:
            raise RuntimeError("patched-boom")

        report = await replay(
            client._network,
            {"workflow": workflow},
            "run",
            payload_protection=config,
            origin=ORIGIN,
        )

        assert isinstance(report.outcome, Corrupt)


@pytest.mark.asyncio
@pytest.mark.parametrize("state", ["rejected_timedout", "rejected_canceled"])
async def test_replay_lifecycle_markers_keep_current_handling(state: str) -> None:
    config = _config()
    async with Client.local(group=ORIGIN, payload_protection=config) as client:
        await client.promises.create(
            "run", param={"func": "workflow", "args": [], "kwargs": {}}
        )
        client._network._promises["run"]["state"] = state
        client._network._promises["run"]["value"] = {}

        def workflow(ctx: Any) -> Any:
            return "patched"

        report = await replay(
            client._network,
            {"workflow": workflow},
            "run",
            payload_protection=config,
            origin=ORIGIN,
        )

        assert isinstance(report.outcome, Completed)
        assert report.outcome.value == "patched"
        assert report.outcome.matches_stored is None
