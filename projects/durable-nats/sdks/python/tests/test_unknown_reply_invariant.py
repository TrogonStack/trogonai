"""An unrecognized reply must never repeat an irreversible effect.

The tests use a counter on the effect. A client settle, a worker task
completion, and a workflow step write each receive an unknown or malformed
reply. The SDK must not send the mutation again, release the task for
redelivery, or report success.
"""

from __future__ import annotations

import json
from typing import Any

import httpx
import pytest

from durable_nats_sdk.codec import JsonCodec
from durable_nats_sdk.connect_network import ConnectNetwork
from durable_nats_sdk.durable import (
    CoroutineEngine,
    _promise_get,
    _settle_promise,
    load_journal,
)
from durable_nats_sdk.effects import VersionEffect
from durable_nats_sdk.local_network import LocalNetwork
from durable_nats_sdk.network import (
    MalformedReplyError,
    NatsNetwork,
    UnknownReplyError,
    is_ambiguous_reply,
)
from durable_nats_sdk.worker import Worker
from tests.test_error_decisions import (
    _ENTRIES,
    _FakeHttpClient,
    _FakeMsg,
    _FakeNats,
    _HybridNetwork,
    _deliver_while_released,
    _http_response,
    _http_transport,
    _nats_transport,
)
from tests.test_retry import _make_task


def _malformed_nats() -> tuple[NatsNetwork, _FakeNats]:
    fake = _FakeNats(_FakeMsg(b'{"kind":'))
    return NatsNetwork(fake, "origin"), fake


def _malformed_http() -> tuple[ConnectNetwork, _FakeHttpClient]:
    response = httpx.Response(
        status_code=200,
        content=b'{"promise": {"id"',
        headers={"content-type": "application/json"},
    )
    client = _FakeHttpClient(response)
    return (
        ConnectNetwork(
            LocalNetwork(),  # type: ignore[arg-type]
            "http://engine.test",
            client,  # type: ignore[arg-type]
        ),
        client,
    )


def _unknown_transport(transport: str) -> tuple[Any, Any]:
    entry = _ENTRIES["unknown_future_error"]
    if transport == "nats":
        return _nats_transport(entry)
    return _http_transport(entry)


async def _settle(network: Any) -> None:
    from durable_nats_sdk.client import Promises

    await Promises(network, JsonCodec()).resolve("p", {"value": 1})


@pytest.mark.parametrize("transport", ["nats", "http"])
async def test_unknown_settle_is_not_retried_or_reported_as_success(
    transport: str,
) -> None:
    network, sent = _unknown_transport(transport)

    with pytest.raises(UnknownReplyError) as caught:
        await _settle(network)

    assert caught.value.status == (418 if transport == "nats" else 400)
    assert is_ambiguous_reply(caught.value)
    assert len(sent.published if transport == "nats" else sent.posts) == 1


@pytest.mark.parametrize("transport", ["nats", "http"])
async def test_malformed_settle_is_not_retried_or_reported_as_success(
    transport: str,
) -> None:
    if transport == "nats":
        network, sent = _malformed_nats()
    else:
        network, sent = _malformed_http()

    with pytest.raises(MalformedReplyError) as caught:
        await _settle(network)

    assert not caught.value.retryable
    assert is_ambiguous_reply(caught.value)
    assert len(sent.published if transport == "nats" else sent.posts) == 1


async def _run_task_completion(
    transport: str,
    malformed: bool,
) -> tuple[int, int, int, int, str]:
    fallback = LocalNetwork()
    _make_task(fallback, "task", "fn", [], tags={})
    if malformed:
        if transport == "nats":
            target, sent = _malformed_nats()
        else:
            target, sent = _malformed_http()
    else:
        target, sent = _unknown_transport(transport)
    network = _HybridNetwork("task.fulfill", target, fallback)
    calls: list[int] = []
    worker = Worker(network, "group", "pid")
    worker.register("fn", lambda ctx: calls.append(1) or "done")

    deliveries = await _deliver_while_released(worker, network, "task")

    target_calls = len(sent.published) if transport == "nats" else len(sent.posts)
    return (
        len(calls),
        deliveries,
        network.release_calls,
        target_calls,
        fallback._promises["task"]["state"],
    )


@pytest.mark.parametrize("transport", ["nats", "http"])
@pytest.mark.parametrize("malformed", [False, True], ids=["unknown", "malformed"])
async def test_unknown_task_completion_does_not_run_the_handler_again(
    transport: str,
    malformed: bool,
) -> None:
    calls, deliveries, releases, target_calls, state = await _run_task_completion(
        transport, malformed
    )

    assert calls == 1
    assert deliveries == 1
    assert releases == 0
    assert target_calls == 1
    assert state == "pending"


async def _run_step_write(
    transport: str,
    malformed: bool,
) -> tuple[int, int, int, int, str]:
    fallback = LocalNetwork()
    _make_task(fallback, "root", "wf", [], tags={})
    if malformed:
        if transport == "nats":
            target, sent = _malformed_nats()
        else:
            target, sent = _malformed_http()
    else:
        target, sent = _unknown_transport(transport)
    network = _HybridNetwork("promise.settle", target, fallback)
    step_calls: list[int] = []

    def step_fn(ctx: Any) -> str:
        step_calls.append(1)
        return "effect"

    def wf(ctx: Any) -> Any:
        value = yield ctx.step(step_fn)
        return value

    worker = Worker(network, "group", "pid")
    worker.register("wf", wf)
    worker.register("step_fn", step_fn)

    deliveries = await _deliver_while_released(worker, network, "root")

    target_calls = len(sent.published) if transport == "nats" else len(sent.posts)
    return (
        len(step_calls),
        deliveries,
        network.release_calls,
        target_calls,
        fallback._promises["root"]["state"],
    )


@pytest.mark.parametrize("transport", ["nats", "http"])
@pytest.mark.parametrize("malformed", [False, True], ids=["unknown", "malformed"])
async def test_unknown_step_write_does_not_run_the_step_again(
    transport: str,
    malformed: bool,
) -> None:
    step_calls, deliveries, releases, target_calls, state = await _run_step_write(
        transport, malformed
    )

    assert step_calls == 1
    assert deliveries == 1
    assert releases == 0
    assert target_calls == 1
    assert state == "pending"


async def test_unknown_http_409_is_not_treated_as_an_already_settled_mutation() -> None:
    client = _FakeHttpClient(
        _http_response(409, {"code": "future_code", "message": "future"})
    )
    network = ConnectNetwork(
        LocalNetwork(),  # type: ignore[arg-type]
        "http://engine.test",
        client,  # type: ignore[arg-type]
    )

    with pytest.raises(UnknownReplyError) as caught:
        await _settle_promise(network, JsonCodec(), "p", "resolved", None)

    assert caught.value.status == 409
    assert caught.value.code == "future_code"
    assert len(client.posts) == 1


async def test_unknown_http_404_is_not_treated_as_missing_evidence() -> None:
    client = _FakeHttpClient(
        _http_response(404, {"code": "future_code", "message": "future"})
    )
    network = ConnectNetwork(
        LocalNetwork(),  # type: ignore[arg-type]
        "http://engine.test",
        client,  # type: ignore[arg-type]
    )

    with pytest.raises(UnknownReplyError) as caught:
        await _promise_get(network, "p")

    assert caught.value.status == 404
    assert len(client.posts) == 1


@pytest.mark.parametrize("transport", ["nats", "http"])
async def test_unknown_journal_read_is_not_wrapped_as_retryable(
    transport: str,
) -> None:
    network, sent = _unknown_transport(transport)

    with pytest.raises(UnknownReplyError):
        await load_journal(network, "root")

    assert len(sent.published if transport == "nats" else sent.posts) == 1


@pytest.mark.parametrize("transport", ["nats", "http"])
async def test_unknown_marker_probe_is_not_wrapped_as_retryable(
    transport: str,
) -> None:
    network, sent = _unknown_transport(transport)
    worker = Worker(network, "group", "pid")

    with pytest.raises(UnknownReplyError):
        await worker._probe_inflight("task")

    assert len(sent.published if transport == "nats" else sent.posts) == 1


@pytest.mark.parametrize("transport", ["nats", "http"])
async def test_unknown_marker_write_is_not_wrapped_as_retryable(
    transport: str,
) -> None:
    network, sent = _unknown_transport(transport)
    worker = Worker(network, "group", "pid")

    with pytest.raises(UnknownReplyError):
        await worker._open_marker("task", 0)

    assert len(sent.published if transport == "nats" else sent.posts) == 1


@pytest.mark.parametrize("transport", ["nats", "http"])
async def test_unknown_version_marker_read_is_not_wrapped_as_retryable(
    transport: str,
) -> None:
    network, sent = _unknown_transport(transport)
    engine = CoroutineEngine(
        network=network,
        codec=JsonCodec(),
        registry={},
        task_id="task",
        pid="pid",
    )

    with pytest.raises(UnknownReplyError):
        await engine._dispatch_version(VersionEffect("task/version", "change", 1, 0))

    assert len(sent.published if transport == "nats" else sent.posts) == 1


async def test_unknown_version_marker_write_is_not_wrapped_as_retryable() -> None:
    fallback = LocalNetwork()
    target, sent = _unknown_transport("http")
    network = _HybridNetwork("promise.settle", target, fallback)
    engine = CoroutineEngine(
        network=network,
        codec=JsonCodec(),
        registry={},
        task_id="task",
        pid="pid",
    )

    with pytest.raises(UnknownReplyError):
        await engine._dispatch_version(VersionEffect("task/version", "change", 1, 0))

    assert len(sent.posts) == 1


async def test_unknown_step_reply_cannot_be_swallowed_into_success() -> None:
    fallback = LocalNetwork()
    _make_task(fallback, "root", "wf", [], tags={})
    target, _ = _unknown_transport("http")
    network = _HybridNetwork("promise.settle", target, fallback)

    def step_fn(ctx: Any) -> str:
        return "effect"

    def wf(ctx: Any) -> Any:
        try:
            yield ctx.step(step_fn)
        except Exception:
            return "caught"
        return "done"

    worker = Worker(network, "group", "pid")
    worker.register("wf", wf)
    worker.register("step_fn", step_fn)

    await _deliver_while_released(worker, network, "root")

    assert fallback._promises["root"]["state"] == "pending"
