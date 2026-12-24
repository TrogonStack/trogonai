"""Offline coverage for function-version registration, routing, and tags."""

from __future__ import annotations

import asyncio
import json
from typing import Any

import pytest

from durable_nats_sdk.client import Client
from durable_nats_sdk.connect_network import _build_http_body
from durable_nats_sdk.context import Context
from durable_nats_sdk.durable import _make_envelope
from durable_nats_sdk.local_network import LocalNetwork
from durable_nats_sdk.network import (
    ServerError,
    UnknownReplyError,
    is_version_mismatch,
    worker_address,
)
from durable_nats_sdk.worker import TaskDelivery, Worker, WorkerSubscription
from durable_nats_sdk.wire import WorkerFunction

from tests._timeouts import HANG_DEADLINE
from tests.test_retry import _make_task

pytestmark = pytest.mark.asyncio


class _RecordingNetwork(LocalNetwork):
    def __init__(self) -> None:
        super().__init__()
        self.sent: list[Any] = []
        self.subscribe_calls: list[tuple[str, str | None]] = []
        self.fail_announce = False

    async def send(self, envelope):
        self.sent.append(envelope)
        if envelope.kind == "worker.announce" and self.fail_announce:
            raise ServerError(503, envelope.kind, "unavailable")
        return await super().send(envelope)

    async def subscribe(self, subject, queue_group=None):
        self.subscribe_calls.append((subject, queue_group))
        return await super().subscribe(subject, queue_group)


async def _wait_until(predicate, timeout: float = HANG_DEADLINE) -> None:
    async def poll() -> None:
        while not predicate():
            await asyncio.sleep(0.005)

    await asyncio.wait_for(poll(), timeout)


def _execute(task_id: str, version: int = 0) -> bytes:
    return json.dumps(
        {
            "kind": "execute",
            "head": {"serverUrl": ""},
            "data": {"task": {"id": task_id, "version": version}},
        }
    ).encode()


async def _promise(network: LocalNetwork, promise_id: str):
    response = await network.send(_make_envelope("promise.get", {"id": promise_id}))
    return response.data["promise"]


async def test_registration_rejects_an_invalid_version_token() -> None:
    worker = Worker(LocalNetwork(), "g", "p")
    with pytest.raises(ValueError, match="function version"):
        worker.register("work", lambda ctx: None, version="bad.version")
    with pytest.raises(ValueError, match="function version"):
        worker.register("work", lambda ctx: None, version="v" * 65)


async def test_registration_after_start_is_rejected() -> None:
    network = _RecordingNetwork()
    worker = Worker(network, "g", "p")
    worker.register("work", lambda ctx: None)
    task = asyncio.create_task(worker.start())
    await _wait_until(lambda: bool(network.subscribe_calls))
    with pytest.raises(RuntimeError, match="before worker start"):
        worker.register("other", lambda ctx: None)
    task.cancel()
    await asyncio.gather(task, return_exceptions=True)


async def test_declaration_has_one_pair_per_registration() -> None:
    worker = Worker(LocalNetwork(), "g", "p")
    worker.register("legacy", lambda ctx: None)
    worker.register("work", lambda ctx: None, version="v2")
    worker.register("work", lambda ctx: None, version="v1")

    assert worker.declaration == (
        WorkerFunction(function="legacy"),
        WorkerFunction(function="work", version="v2"),
        WorkerFunction(function="work", version="v1"),
    )
    assert worker._declaration_wire() == [
        {"function": "legacy"},
        {"function": "work", "version": "v2"},
        {"function": "work", "version": "v1"},
    ]


async def test_declaration_bound_is_enforced_at_start() -> None:
    worker = Worker(LocalNetwork(), "g", "p")
    for index in range(256):
        worker.register(f"fn-{index}", lambda ctx: None, version="v1")
    assert len(worker.declaration) == 256

    too_many = Worker(LocalNetwork(), "g", "p")
    for index in range(257):
        too_many.register(f"fn-{index}", lambda ctx: None, version="v1")
    with pytest.raises(ValueError, match="256"):
        await too_many.start()


async def test_version_only_worker_has_no_legacy_subscription() -> None:
    network = _RecordingNetwork()
    worker = Worker(network, "g", "p")
    worker.register("work", lambda ctx: None, version="v2")
    task = asyncio.create_task(worker.start())
    await _wait_until(lambda: bool(network.subscribe_calls))
    try:
        assert network.subscribe_calls == [("workers.g.v2", "work.v2")]
        assert worker.subscriptions == (
            WorkerSubscription("workers.g.v2", "work.v2"),
        )
        assert "workers.g" not in network._subs
    finally:
        task.cancel()
        await asyncio.gather(task, return_exceptions=True)


async def test_legacy_and_versioned_subscriptions_share_one_worker() -> None:
    network = _RecordingNetwork()
    worker = Worker(network, "g", "p")
    worker.register("legacy", lambda ctx: None)
    worker.register("work", lambda ctx: None, version="v2")
    task = asyncio.create_task(worker.start())
    await _wait_until(lambda: len(network.subscribe_calls) == 2)
    try:
        assert network.subscribe_calls == [
            ("workers.g", "workflow-consumers"),
            ("workers.g.v2", "work.v2"),
        ]
        assert worker.subscriptions == (
            WorkerSubscription("workers.g", "workflow-consumers"),
            WorkerSubscription("workers.g.v2", "work.v2"),
        )
    finally:
        task.cancel()
        await asyncio.gather(task, return_exceptions=True)


class _AcquireCountingNetwork(_RecordingNetwork):
    def __init__(self) -> None:
        super().__init__()
        self.acquire_calls = 0

    async def send(self, envelope):
        if envelope.kind == "task.acquire":
            self.acquire_calls += 1
        return await super().send(envelope)


async def test_delivery_on_two_subscriptions_executes_once() -> None:
    network = _AcquireCountingNetwork()
    _make_task(network, "dup", "work", [])
    runs = 0

    def work(ctx: Context) -> str:
        nonlocal runs
        runs += 1
        return "done"

    worker = Worker(network, "g", "p")
    worker.register("work", work)
    worker.register("work", work, version="v2")
    task = asyncio.create_task(worker.start())
    await _wait_until(lambda: len(network.subscribe_calls) == 2)
    try:
        message = _execute("dup", 0)
        await asyncio.gather(
            network._subs["workers.g"][0].push(message),
            network._subs["workers.g.v2"][0].push(message),
        )
        await _wait_until(lambda: network._promises["dup"]["state"] == "resolved")
        assert runs == 1
        assert network.acquire_calls == 1
    finally:
        task.cancel()
        await asyncio.gather(task, return_exceptions=True)


class _VersionMismatchNetwork(_RecordingNetwork):
    def __init__(self) -> None:
        super().__init__()
        self.acquire_calls = 0
        self.mismatch = True

    async def send(self, envelope):
        if envelope.kind == "task.acquire" and self.mismatch:
            self.acquire_calls += 1
            self.sent.append(envelope)
            raise ServerError(
                409,
                envelope.kind,
                {"reason": "version_mismatch", "code": "version_mismatch"},
            )
        return await super().send(envelope)


async def test_version_mismatch_is_not_mine_and_is_not_a_failure(
    caplog: pytest.LogCaptureFixture,
) -> None:
    network = _VersionMismatchNetwork()
    _make_task(
        network,
        "mismatch",
        "work@v2",
        [],
        tags={"workflow:fn": "work", "workflow:fn-version": "v2"},
    )
    calls = 0

    def work(ctx: Context) -> str:
        nonlocal calls
        calls += 1
        return "ran"

    worker = Worker(network, "g", "p")
    worker.register("work", work, version="v2")
    worker._failed_attempts.set_count("mismatch", 2)

    caplog.set_level("DEBUG", logger="durable_nats_sdk.worker")
    await worker._execute_task("mismatch", 0)
    await worker._execute_task("mismatch", 0)

    assert calls == 0
    assert network.acquire_calls == 2
    assert worker.retry_attempt("mismatch") == 2
    assert {envelope.kind for envelope in network.sent} == {"task.acquire"}
    assert sum(
        "not for this worker's declaration" in record.message
        for record in caplog.records
    ) == 1


async def test_version_mismatch_log_memory_is_bounded(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr(
        "durable_nats_sdk.worker._VERSION_MISMATCH_LOG_CAPACITY", 2
    )
    worker = Worker(LocalNetwork(), "g", "p")
    worker._note_version_mismatch(TaskDelivery("a", 0))
    worker._note_version_mismatch(TaskDelivery("b", 0))
    worker._note_version_mismatch(TaskDelivery("c", 0))
    assert tuple(worker._version_mismatch_logged) == (
        TaskDelivery("b", 0),
        TaskDelivery("c", 0),
    )


async def test_version_mismatch_detects_connect_message_and_rejects_unknown_replies() -> None:
    assert not is_version_mismatch(
        ServerError(409, "task.acquire", "ownership lost during version_mismatch check")
    )
    assert is_version_mismatch(
        ServerError(409, "task.acquire", "version_mismatch")
    )
    assert not is_version_mismatch(
        ServerError(409, "task.acquire", "conflict")
    )
    assert not is_version_mismatch(
        UnknownReplyError(409, "task.acquire", "version_mismatch")
    )


async def test_announce_is_sent_once_after_subscriptions_are_ready() -> None:
    network = _RecordingNetwork()
    worker = Worker(network, "g", "p")
    worker.register("legacy", lambda ctx: None)
    worker.register("work", lambda ctx: None, version="v2")
    task = asyncio.create_task(worker.start())
    await _wait_until(
        lambda: any(
            envelope.kind == "worker.announce" for envelope in network.sent
        )
    )
    try:
        announces = [
            envelope for envelope in network.sent
            if envelope.kind == "worker.announce"
        ]
        assert len(announces) == 1
        assert announces[0].data == {
            "group": "g",
            "declaration": [
                {"function": "legacy"},
                {"function": "work", "version": "v2"},
            ],
        }
        assert network.subscribe_calls == [
            ("workers.g", "workflow-consumers"),
            ("workers.g.v2", "work.v2"),
        ]
    finally:
        task.cancel()
        await asyncio.gather(task, return_exceptions=True)


async def test_failed_announce_does_not_stop_the_worker() -> None:
    network = _RecordingNetwork()
    network.fail_announce = True
    _make_task(network, "announce-failure", "work", [])
    worker = Worker(network, "g", "p")
    worker.register("work", lambda ctx: "done")
    worker.register("other", lambda ctx: None, version="v2")
    task = asyncio.create_task(worker.start())
    await _wait_until(lambda: bool(network.subscribe_calls))
    try:
        assert not task.done()
        await network._subs["workers.g"][0].push(
            _execute("announce-failure", 0)
        )
        await _wait_until(
            lambda: network._promises["announce-failure"]["state"] == "resolved"
        )
        assert any(
            envelope.kind == "worker.announce" for envelope in network.sent
        )
    finally:
        task.cancel()
        await asyncio.gather(task, return_exceptions=True)


async def test_legacy_only_worker_acquires_without_a_declaration() -> None:
    network = _RecordingNetwork()
    _make_task(network, "legacy-acquire", "work", [])
    worker = Worker(network, "g", "p")
    worker.register("work", lambda ctx: "done")

    assert worker.declaration == (WorkerFunction(function="work"),)
    await worker._execute_task("legacy-acquire", 0)

    acquire = next(
        envelope for envelope in network.sent
        if envelope.kind == "task.acquire"
    )
    assert "declaration" not in acquire.data


async def test_legacy_only_worker_sends_no_announce() -> None:
    network = _RecordingNetwork()
    worker = Worker(network, "g", "p")
    worker.register("work", lambda ctx: None)
    task = asyncio.create_task(worker.start())
    await _wait_until(lambda: bool(network.subscribe_calls))
    try:
        await asyncio.sleep(0.05)
        assert not any(
            envelope.kind == "worker.announce" for envelope in network.sent
        )
    finally:
        task.cancel()
        await asyncio.gather(task, return_exceptions=True)


async def test_versionless_start_keeps_the_previous_wire_shape() -> None:
    network = LocalNetwork()
    client = Client(network, "g", "p")
    await client.workflows.start("plain", "work")

    promise = network._promises["plain"]
    assert promise["tags"] == {
        "workflow:fn": "work",
        "workflow:target": worker_address("g"),
    }
    assert "workflow:fn-version" not in promise["tags"]
    assert promise["param"] == {
        "data": promise["param"]["data"],
    }
    from durable_nats_sdk.codec import JsonCodec
    from durable_nats_sdk.wire import Value

    decoded = JsonCodec().decode(Value.model_validate(promise["param"]))
    assert decoded == {"func": "work", "args": [], "kwargs": {}}


async def test_versioned_start_writes_function_and_version_tags() -> None:
    network = LocalNetwork()
    client = Client(network, "g", "p")
    await client.workflows.start("explicit", "work", version="v2")
    await client.workflows.start("sugar", "work@v3")

    explicit = network._promises["explicit"]
    assert explicit["tags"]["workflow:fn"] == "work"
    assert explicit["tags"]["workflow:fn-version"] == "v2"

    sugar = network._promises["sugar"]
    assert sugar["tags"]["workflow:fn"] == "work"
    assert sugar["tags"]["workflow:fn-version"] == "v3"


async def test_connect_start_body_preserves_version_tags() -> None:
    captured: dict[str, Any] = {}

    class _Capture(LocalNetwork):
        async def send(self, envelope):
            if envelope.kind == "promise.create":
                captured.update(envelope.data)
            return await super().send(envelope)

    client = Client(_Capture(), "g", "p")
    await client.workflows.start("connect-version", "work", version="v2")

    body = _build_http_body("promise.create", captured, "origin")
    assert body["tags"]["workflow:fn"] == "work"
    assert body["tags"]["workflow:fn-version"] == "v2"


async def test_lfc_child_writes_version_tag() -> None:
    network = LocalNetwork()
    _make_task(network, "root-lfc", "workflow", [])

    def child(ctx: Context) -> str:
        return "child"

    def workflow(ctx: Context):
        return (yield ctx.lfc.run("child", version="v2"))

    worker = Worker(network, "g", "p")
    worker.register("workflow", workflow)
    worker.register("child", child, version="v2")
    await worker._execute_task("root-lfc", 0)

    child_promise = network._promises["root-lfc/0"]
    assert child_promise["tags"]["workflow:fn"] == "child"
    assert child_promise["tags"]["workflow:fn-version"] == "v2"
    assert child_promise["param"]["data"]


async def test_lfi_child_writes_version_tag() -> None:
    network = LocalNetwork()
    _make_task(network, "root-lfi", "workflow", [])

    def child(ctx: Context) -> str:
        return "child"

    def workflow(ctx: Context):
        return (yield ctx.lfi.run("child", version="v2"))

    worker = Worker(network, "g", "p")
    worker.register("workflow", workflow)
    worker.register("child", child, version="v2")
    await worker._execute_task("root-lfi", 0)

    child_promise = network._promises["root-lfi/0"]
    assert child_promise["tags"]["workflow:fn"] == "child"
    assert child_promise["tags"]["workflow:fn-version"] == "v2"
    assert child_promise["state"] == "resolved"


async def test_child_name_at_version_sugar_writes_version_tag() -> None:
    network = LocalNetwork()
    _make_task(network, "root-sugar", "workflow", [])

    def child(ctx: Context) -> str:
        return "child"

    def workflow(ctx: Context):
        return (yield ctx.lfc.run("child@v2"))

    worker = Worker(network, "g", "p")
    worker.register("workflow", workflow)
    worker.register("child", child, version="v2")
    await worker._execute_task("root-sugar", 0)

    child_promise = network._promises["root-sugar/0"]
    assert child_promise["tags"]["workflow:fn"] == "child"
    assert child_promise["tags"]["workflow:fn-version"] == "v2"


async def test_versionless_child_omits_version_tag() -> None:
    network = LocalNetwork()
    _make_task(network, "root-plain-child", "workflow", [])

    def child(ctx: Context) -> str:
        return "child"

    def workflow(ctx: Context):
        return (yield ctx.lfc.run("child"))

    worker = Worker(network, "g", "p")
    worker.register("workflow", workflow)
    worker.register("child", child)
    await worker._execute_task("root-plain-child", 0)

    child_promise = network._promises["root-plain-child/0"]
    assert child_promise["tags"]["workflow:fn"] == "child"
    assert "workflow:fn-version" not in child_promise["tags"]


async def test_detached_child_writes_version_tag() -> None:
    network = LocalNetwork()
    _make_task(network, "root-detached", "workflow", [])

    def child(ctx: Context) -> str:
        return "child"

    def workflow(ctx: Context):
        return (yield ctx.detached("child", version="v2"))

    worker = Worker(network, "g", "p")
    worker.register("workflow", workflow)
    worker.register("child", child, version="v2")
    await worker._execute_task("root-detached", 0)
    await _wait_until(lambda: "root-detached/0" in network._promises)

    child_promise = network._promises["root-detached/0"]
    assert child_promise["tags"]["workflow:fn"] == "child"
    assert child_promise["tags"]["workflow:fn-version"] == "v2"


async def test_race_child_writes_version_tag() -> None:
    network = LocalNetwork()
    _make_task(network, "root-race", "workflow", [])

    def child(ctx: Context) -> str:
        return "child"

    def workflow(ctx: Context):
        return (
            yield ctx.race(
                ctx.lfc.run("child", version="v2"),
                ctx.sleep(30),
            )
        )

    worker = Worker(network, "g", "p")
    worker.register("workflow", workflow)
    worker.register("child", child, version="v2")
    await worker._execute_task("root-race", 0)

    child_promise = network._promises["root-race/0"]
    assert child_promise["tags"]["workflow:fn"] == "child"
    assert child_promise["tags"]["workflow:fn-version"] == "v2"


async def test_old_param_formats_resume_on_legacy_registration() -> None:
    for func_ref in ("work", "work@1"):
        network = LocalNetwork()
        _make_task(network, f"old-{func_ref}", func_ref, [])
        calls = 0

        def work(ctx: Context) -> str:
            nonlocal calls
            calls += 1
            return "ok"

        worker = Worker(network, "g", "p")
        worker.register("work", work)
        await worker._execute_task(f"old-{func_ref}", 0)
        assert calls == 1


async def test_old_plain_param_resumes_on_version_one_registration() -> None:
    network = LocalNetwork()
    _make_task(network, "old-v1", "work", [])
    calls = 0

    def work(ctx: Context) -> str:
        nonlocal calls
        calls += 1
        return "ok"

    worker = Worker(network, "g", "p")
    worker.register("work", work, version=1)
    await worker._execute_task("old-v1", 0)
    assert calls == 1


async def test_versioned_acquire_carries_the_full_declaration() -> None:
    network = _RecordingNetwork()
    _make_task(
        network,
        "declared",
        "work@v2",
        [],
        tags={"workflow:fn": "work", "workflow:fn-version": "v2"},
    )
    worker = Worker(network, "g", "p")
    worker.register("legacy", lambda ctx: None)
    worker.register("work", lambda ctx: None, version="v2")
    await worker._execute_task("declared", 0)

    acquire = next(
        envelope for envelope in network.sent
        if envelope.kind == "task.acquire"
    )
    assert acquire.data["declaration"] == [
        {"function": "legacy"},
        {"function": "work", "version": "v2"},
    ]
