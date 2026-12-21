from __future__ import annotations

import asyncio
import json
from typing import Any
from unittest.mock import AsyncMock, MagicMock

import httpx
import pytest

from durable_nats_sdk.connect_network import ConnectNetwork
from durable_nats_sdk.client import Client
from durable_nats_sdk.errors import (
    EngineIncompatibleError,
    EngineUnavailableError,
)
from durable_nats_sdk.network import Network, ServerError, discover_engine
from durable_nats_sdk.wire import (
    ENGINE_INFO_CAPABILITY,
    ENGINE_INFO_SCOPE,
    VERSION,
    ResponseEnvelope,
    ResponseHead,
)
from durable_nats_sdk.worker import Worker

pytestmark = pytest.mark.asyncio


def _info(capabilities: set[str] | None = None) -> dict[str, Any]:
    return {
        "protocolVersion": VERSION,
        "engineVersion": "0.1.0",
        "instanceId": "engine-test-instance",
        "capabilities": sorted({ENGINE_INFO_CAPABILITY} if capabilities is None else capabilities),
        "scope": ENGINE_INFO_SCOPE,
    }


class _Subscription:
    def __init__(self) -> None:
        self._queue: asyncio.Queue[bytes] = asyncio.Queue()

    @property
    def messages(self) -> "_Subscription":
        return self

    def __aiter__(self) -> "_Subscription":
        return self

    async def __anext__(self) -> Any:
        return await self._queue.get()

    async def unsubscribe(self) -> None:
        return None


class _Network(Network):
    def __init__(
        self,
        *,
        info: dict[str, Any] | None = None,
        errors: list[BaseException] | None = None,
    ) -> None:
        self._info = info if info is not None else _info()
        self._errors = list(errors or [])
        self.engine_requests = 0
        self.subscribe_calls = 0

    async def send(self, envelope: Any) -> ResponseEnvelope:
        assert envelope.kind == "engine.info"
        self.engine_requests += 1
        if self._errors:
            raise self._errors.pop(0)
        return ResponseEnvelope(
            kind=envelope.kind,
            head=ResponseHead(
                corrId=envelope.head.corr_id,
                status=200,
                version=VERSION,
            ),
            data=self._info,
        )

    async def subscribe(self, subject: str, queue_group: str | None = None) -> _Subscription:
        self.subscribe_calls += 1
        return _Subscription()

    async def close(self) -> None:
        return None


async def _start_until_subscribed(worker: Worker, network: _Network) -> asyncio.Task[None]:
    if not worker._registry:
        worker.register("noop", lambda ctx: None)
    task = asyncio.create_task(worker.start())
    for _ in range(100):
        if network.subscribe_calls:
            return task
        await asyncio.sleep(0.005)
    task.cancel()
    await task
    raise AssertionError("worker did not subscribe")


async def test_discovery_returns_the_responding_instance_contract():
    info = await discover_engine(_Network())
    assert info.capabilities == frozenset({ENGINE_INFO_CAPABILITY})
    assert info.scope == ENGINE_INFO_SCOPE
    assert info.instance_id == "engine-test-instance"


async def test_client_exposes_engine_discovery():
    client = Client(_Network(), "discovery", "pid")
    info = await client.engine_info()
    assert info.instance_id == "engine-test-instance"


async def test_legacy_engine_is_incompatible():
    network = _Network(errors=[ServerError(400, "engine.info", "bad request")])
    with pytest.raises(EngineIncompatibleError):
        await discover_engine(network)


@pytest.mark.parametrize("status", [408, 429, 503])
async def test_transient_status_allows_a_worker_to_retry(status):
    network = _Network(errors=[ServerError(status, "engine.info", "retry later")])
    worker = Worker(network, "group", "pid", required_capabilities={ENGINE_INFO_CAPABILITY})
    with pytest.raises(EngineUnavailableError):
        await worker.start()
    assert network.subscribe_calls == 0
    task = await _start_until_subscribed(worker, network)
    task.cancel()
    await task


@pytest.mark.parametrize("status", [401, 403])
async def test_access_failure_preserves_the_transport_error(status):
    error = ServerError(status, "engine.info", "access denied")
    with pytest.raises(ServerError) as caught:
        await discover_engine(_Network(errors=[error]))
    assert caught.value is error


async def test_unimplemented_discovery_is_incompatible():
    error = ServerError(501, "engine.info", "method unimplemented")
    with pytest.raises(EngineIncompatibleError):
        await discover_engine(_Network(errors=[error]))


async def test_unavailable_engine_can_recover_on_a_later_attempt():
    network = _Network(errors=[TimeoutError("no responder")])
    with pytest.raises(EngineUnavailableError):
        await discover_engine(network)
    info = await discover_engine(network)
    assert info.capabilities == frozenset({ENGINE_INFO_CAPABILITY})


async def test_worker_with_compatible_requirement_subscribes():
    network = _Network()
    worker = Worker(
        network,
        "discovery",
        "pid",
        required_capabilities={ENGINE_INFO_CAPABILITY},
    )
    task = await _start_until_subscribed(worker, network)
    assert network.engine_requests == 1
    assert worker.engine_info is not None
    task.cancel()
    await task


async def test_missing_capability_fails_before_subscription_or_user_code():
    network = _Network(info=_info(set()))
    worker = Worker(
        network,
        "discovery",
        "pid",
        required_capabilities={"engine.recovery.v1"},
    )
    called = False

    def user_code(ctx: Any) -> None:
        nonlocal called
        called = True

    worker.register("user_code", user_code)
    with pytest.raises(EngineIncompatibleError) as exc_info:
        await worker.start()
    assert exc_info.value.missing_capabilities == frozenset({"engine.recovery.v1"})
    assert network.subscribe_calls == 0
    assert not called


async def test_unavailable_engine_fails_before_subscription():
    network = _Network(errors=[TimeoutError("no responder")])
    worker = Worker(
        network,
        "discovery",
        "pid",
        required_capabilities={ENGINE_INFO_CAPABILITY},
    )
    with pytest.raises(EngineUnavailableError):
        await worker.start()
    assert network.subscribe_calls == 0


async def test_optional_missing_capability_does_not_block_worker():
    network = _Network(info=_info(set()))
    worker = Worker(
        network,
        "discovery",
        "pid",
        optional_capabilities={"engine.recovery.v1"},
    )
    task = await _start_until_subscribed(worker, network)
    assert network.engine_requests == 1
    task.cancel()
    await task


async def test_worker_defaults_do_not_probe_discovery():
    network = _Network()
    worker = Worker(network, "discovery", "pid")
    task = await _start_until_subscribed(worker, network)
    assert network.engine_requests == 0
    task.cancel()
    await task


async def test_connect_engine_info_uses_http_path():
    inner = MagicMock()
    inner._origin = "discovery"
    http_client = MagicMock(spec=httpx.AsyncClient)
    http_client.post = AsyncMock(
        return_value=httpx.Response(
            status_code=200,
            content=json.dumps(_info()).encode(),
            headers={"content-type": "application/json"},
        )
    )
    network = ConnectNetwork(inner, "http://localhost:9999", http_client)

    info = await discover_engine(network)

    assert info.capabilities == frozenset({ENGINE_INFO_CAPABILITY})
    url = http_client.post.call_args.args[0]
    assert url.endswith("/durable_nats.v1.EngineService/Info")


async def test_connect_legacy_engine_is_incompatible():
    inner = MagicMock()
    inner._origin = "discovery"
    http_client = MagicMock(spec=httpx.AsyncClient)
    http_client.post = AsyncMock(
        return_value=httpx.Response(
            status_code=404,
            content=b"not found",
            headers={"content-type": "text/plain"},
        )
    )
    network = ConnectNetwork(inner, "http://localhost:9999", http_client)

    with pytest.raises(EngineIncompatibleError):
        await discover_engine(network)
