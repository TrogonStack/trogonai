"""Typed payload-limit behavior for transports, local state, and workers."""

from __future__ import annotations

import json
from types import SimpleNamespace
from typing import Any

import pytest

import durable_nats_sdk
from durable_nats_sdk.codec import JsonCodec
from durable_nats_sdk.connect_network import (
    DEFAULT_CONNECT_BODY_LIMIT,
    ConnectNetwork,
    _build_http_body,
    _encode_http_body,
)
from durable_nats_sdk.durable import _make_envelope, _promise_get
from durable_nats_sdk.errors import (
    PAYLOAD_TOO_LARGE_CODE,
    PayloadTooLargeError,
)
from durable_nats_sdk.local_network import LocalNetwork
from durable_nats_sdk.network import (
    NatsNetwork,
    ServerError,
    UnknownReplyError,
    is_infrastructure_error,
)
from durable_nats_sdk.retry import ExponentialRetry, classify_retry_failure
from durable_nats_sdk.wire import VERSION, Value
from durable_nats_sdk.worker import Worker, _is_payload_too_large_failure
from tests.test_retry import _make_task

pytestmark = pytest.mark.asyncio

CODEC = JsonCodec()

_PROMISE = {
    "id": "p",
    "state": "pending",
    "param": {},
    "value": {},
    "tags": {},
    "timeoutAt": 1,
    "createdAt": 1,
}


class _FakeMsg:
    def __init__(
        self, data: bytes, headers: dict[str, str] | None = None
    ) -> None:
        self.data = data
        self.headers = headers or {}


class _FakeSub:
    def __init__(self, reply: _FakeMsg | None) -> None:
        self._reply = reply

    async def next_msg(self) -> _FakeMsg:
        assert self._reply is not None
        return self._reply

    async def unsubscribe(self) -> None:
        return None


_REPLY_HEADER_BYTES = len(b"NATS/1.0\r\nWorkflow-Reply-To: _INBOX.test\r\n\r\n")


class _FakeNats:
    def __init__(
        self,
        reply: _FakeMsg | None = None,
        *,
        max_payload: int | None = None,
    ) -> None:
        self._reply = reply
        if max_payload is not None:
            self.max_payload = max_payload
        self.published: list[tuple[str, bytes, dict[str, str] | None]] = []

    def new_inbox(self) -> str:
        return "_INBOX.test"

    async def subscribe(self, _subject: str) -> _FakeSub:
        return _FakeSub(self._reply)

    async def publish(
        self,
        subject: str,
        payload: bytes,
        headers: dict[str, str] | None = None,
    ) -> None:
        self.published.append((subject, payload, headers))


class _FakeHttpClient:
    def __init__(self, response: Any) -> None:
        self._response = response
        self.posts: list[tuple[str, Any]] = []

    async def post(self, url: str, json: Any = None) -> Any:
        self.posts.append((url, json))
        return self._response


class _FailingFulfillNetwork(LocalNetwork):
    def __init__(
        self, error: PayloadTooLargeError, *, always: bool = False
    ) -> None:
        super().__init__()
        self._error = error
        self._always = always
        self.failed = False
        self.fulfill_attempts = 0

    async def send(self, envelope: Any) -> Any:
        if envelope.kind == "task.fulfill":
            self.fulfill_attempts += 1
            if self._always or not self.failed:
                self.failed = True
                raise self._error
        return await super().send(envelope)


def _response(
    *,
    kind: str = "promise.create",
    status: int = 200,
    data: Any = None,
) -> _FakeMsg:
    body = {
        "kind": kind,
        "head": {"corrId": "corr", "status": status, "version": VERSION},
        "data": {} if data is None else data,
    }
    return _FakeMsg(json.dumps(body).encode())


def _http_response(status: int, body: Any) -> Any:
    import httpx

    return httpx.Response(
        status_code=status,
        content=json.dumps(body).encode(),
        headers={"content-type": "application/json"},
    )


def _prepared_envelope(
    kind: str = "promise.create",
    data: dict[str, Any] | None = None,
) -> Any:
    envelope = _make_envelope(kind, data or {})
    envelope.head.corr_id = "0" * 32
    envelope.head.version = VERSION
    envelope.head.origin = "origin"
    return envelope


def _promise_create_data(param: Value, promise_id: str = "p") -> dict[str, Any]:
    return {
        "id": promise_id,
        "timeoutAt": 4_000_000_000_000,
        "param": param.model_dump_wire(),
        "tags": {},
    }


def test_payload_too_large_error_is_public_and_not_retryable() -> None:
    assert durable_nats_sdk.PayloadTooLargeError is PayloadTooLargeError
    assert durable_nats_sdk.PAYLOAD_TOO_LARGE_CODE == "payload_too_large"

    error = PayloadTooLargeError(
        "promise.create", size=11, limit=10, limit_kind="transport"
    )

    assert error.code == PAYLOAD_TOO_LARGE_CODE
    assert error.operation == "promise.create"
    assert error.size == 11
    assert error.observed_size == 11
    assert error.limit == 10
    assert error.limit_kind == "transport"
    assert error.retryable is False
    assert error.is_infrastructure is False
    assert is_infrastructure_error(error) is False
    assert classify_retry_failure(error) == "business"


async def test_payload_too_large_error_does_not_echo_payload() -> None:
    secret = "sensitive-payload-value"
    envelope = _prepared_envelope(
        "promise.create", {"id": "p", "note": secret}
    )
    fake = _FakeNats(_response(), max_payload=16)

    with pytest.raises(PayloadTooLargeError) as caught:
        await NatsNetwork(fake, "origin").send(envelope)

    assert secret not in str(caught.value)
    assert secret not in repr(caught.value.data)
    assert fake.published == []


async def test_nats_pre_send_allows_request_exactly_at_max_payload() -> None:
    envelope = _prepared_envelope(
        "promise.create", _promise_create_data(CODEC.encode({"value": "x"}))
    )
    limit = len(envelope.to_bytes()) + _REPLY_HEADER_BYTES
    fake = _FakeNats(_response(), max_payload=limit)

    await NatsNetwork(fake, "origin").send(envelope)

    assert len(fake.published) == 1


async def test_nats_pre_send_rejects_request_one_byte_over_max_payload() -> None:
    envelope = _prepared_envelope(
        "promise.create", _promise_create_data(CODEC.encode({"value": "x"}))
    )
    limit = len(envelope.to_bytes()) + _REPLY_HEADER_BYTES
    fake = _FakeNats(_response(), max_payload=limit - 1)

    with pytest.raises(PayloadTooLargeError) as caught:
        await NatsNetwork(fake, "origin").send(envelope)

    assert caught.value.operation == "promise.create"
    assert caught.value.size == limit
    assert caught.value.limit == limit - 1
    assert caught.value.limit_kind == "transport"
    assert fake.published == []


async def test_nats_pre_send_counts_header_bytes_the_server_measures() -> None:
    envelope = _prepared_envelope(
        "promise.create", _promise_create_data(CODEC.encode({"value": "x"}))
    )
    payload_only = len(envelope.to_bytes())
    fake = _FakeNats(_response(), max_payload=payload_only)

    with pytest.raises(PayloadTooLargeError) as caught:
        await NatsNetwork(fake, "origin").send(envelope)

    assert caught.value.size == payload_only + _REPLY_HEADER_BYTES
    assert fake.published == []


async def test_nats_pre_send_uses_connected_server_max_payload() -> None:
    envelope = _prepared_envelope(
        "promise.create", _promise_create_data(CODEC.encode({"value": "x" * 100}))
    )
    fake = _FakeNats(_response(), max_payload=64)

    with pytest.raises(PayloadTooLargeError) as caught:
        await NatsNetwork(fake, "origin").send(envelope)

    assert caught.value.limit == 64
    assert caught.value.size > 64
    assert fake.published == []


async def test_nats_state_refusal_maps_to_typed_error() -> None:
    message = "resulting state of 999 bytes exceeds the 512 byte payload limit"
    fake = _FakeNats(_response(status=400, data=message))

    with pytest.raises(PayloadTooLargeError) as caught:
        await NatsNetwork(fake, "origin").send(_prepared_envelope())

    assert caught.value.operation == "promise.create"
    assert caught.value.size == 999
    assert caught.value.limit == 512
    assert caught.value.limit_kind == "state"
    assert caught.value.status == 400
    assert caught.value.data == message


async def test_nats_other_400_keeps_server_error() -> None:
    fake = _FakeNats(_response(status=400, data="bad request"))

    with pytest.raises(ServerError) as caught:
        await NatsNetwork(fake, "origin").send(_prepared_envelope())

    assert not isinstance(caught.value, PayloadTooLargeError)
    assert caught.value.status == 400
    assert caught.value.data == "bad request"


def test_connect_body_limit_defaults_to_engine_limit() -> None:
    assert DEFAULT_CONNECT_BODY_LIMIT == 4_194_304
    inner = SimpleNamespace(_origin="origin")
    network = ConnectNetwork(inner, "http://engine.test", _FakeHttpClient(None))

    assert network.body_limit == 4_194_304


def test_connect_body_limit_is_an_option() -> None:
    inner = SimpleNamespace(_origin="origin")
    network = ConnectNetwork(
        inner,
        "http://engine.test",
        _FakeHttpClient(None),
        body_limit=1234,
    )

    assert network.body_limit == 1234

    with pytest.raises(ValueError):
        ConnectNetwork(
            inner,
            "http://engine.test",
            _FakeHttpClient(None),
            body_limit=0,
        )


async def test_connect_pre_send_allows_body_exactly_at_limit() -> None:
    envelope = _prepared_envelope("promise.get", {"id": "p"})
    body = _build_http_body("promise.get", envelope.data, "origin")
    limit = len(_encode_http_body(body))
    http = _FakeHttpClient(_http_response(200, {"promise": _PROMISE}))
    network = ConnectNetwork(
        SimpleNamespace(_origin="origin"),
        "http://engine.test",
        http,
        body_limit=limit,
    )

    await network.send(envelope)

    assert len(http.posts) == 1


async def test_connect_pre_send_rejects_body_one_byte_over_limit() -> None:
    envelope = _prepared_envelope("promise.get", {"id": "p"})
    body = _build_http_body("promise.get", envelope.data, "origin")
    limit = len(_encode_http_body(body))
    http = _FakeHttpClient(_http_response(200, {"promise": _PROMISE}))
    network = ConnectNetwork(
        SimpleNamespace(_origin="origin"),
        "http://engine.test",
        http,
        body_limit=limit - 1,
    )

    with pytest.raises(PayloadTooLargeError) as caught:
        await network.send(envelope)

    assert caught.value.operation == "promise.get"
    assert caught.value.size == limit
    assert caught.value.limit == limit - 1
    assert caught.value.limit_kind == "transport"
    assert caught.value.status == 429
    assert http.posts == []


async def test_connect_429_body_limit_maps_to_typed_error() -> None:
    message = "request body size exceeds limit 4194304"
    http = _FakeHttpClient(
        _http_response(
            429,
            {"code": "resource_exhausted", "message": message},
        )
    )
    network = ConnectNetwork(
        SimpleNamespace(_origin="origin"), "http://engine.test", http
    )

    with pytest.raises(PayloadTooLargeError) as caught:
        await network.send(_prepared_envelope("promise.get", {"id": "p"}))

    assert caught.value.operation == "promise.get"
    assert caught.value.size is None
    assert caught.value.limit == 4_194_304
    assert caught.value.limit_kind == "transport"
    assert caught.value.status == 429
    assert caught.value.data == message


async def test_connect_other_resource_exhausted_keeps_unknown_reply() -> None:
    http = _FakeHttpClient(
        _http_response(
            429,
            {"code": "resource_exhausted", "message": "quota reached"},
        )
    )
    network = ConnectNetwork(
        SimpleNamespace(_origin="origin"), "http://engine.test", http
    )

    with pytest.raises(UnknownReplyError) as caught:
        await network.send(_prepared_envelope("promise.get", {"id": "p"}))

    assert caught.value.status == 429
    assert caught.value.code == "resource_exhausted"


async def test_connect_state_refusal_maps_to_typed_error() -> None:
    message = "resulting state of 777 bytes exceeds the 512 byte payload limit"
    http = _FakeHttpClient(
        _http_response(
            400,
            {"code": "invalid_argument", "message": message},
        )
    )
    network = ConnectNetwork(
        SimpleNamespace(_origin="origin"), "http://engine.test", http
    )

    with pytest.raises(PayloadTooLargeError) as caught:
        await network.send(
            _prepared_envelope(
                "promise.create", _promise_create_data(CODEC.encode({}))
            )
        )

    assert caught.value.operation == "promise.create"
    assert caught.value.size == 777
    assert caught.value.limit == 512
    assert caught.value.limit_kind == "state"
    assert caught.value.status == 400
    assert caught.value.data == message


async def test_connect_other_invalid_argument_keeps_server_error() -> None:
    http = _FakeHttpClient(
        _http_response(
            400,
            {"code": "invalid_argument", "message": "bad request"},
        )
    )
    network = ConnectNetwork(
        SimpleNamespace(_origin="origin"), "http://engine.test", http
    )

    with pytest.raises(ServerError) as caught:
        await network.send(
            _prepared_envelope(
                "promise.create", _promise_create_data(CODEC.encode({}))
            )
        )

    assert not isinstance(caught.value, PayloadTooLargeError)
    assert caught.value.status == 400


async def test_local_state_limit_raises_typed_error() -> None:
    network = LocalNetwork(payload_limit=512)
    envelope = _make_envelope(
        "promise.create",
        _promise_create_data(CODEC.encode({"blob": "x" * 2_000}), "too-big"),
    )

    with pytest.raises(PayloadTooLargeError) as caught:
        await network.send(envelope)

    assert caught.value.operation == "promise.create"
    assert caught.value.size is not None
    assert caught.value.size > 512
    assert caught.value.limit == 512
    assert caught.value.limit_kind == "state"
    assert isinstance(caught.value.data, str)
    assert caught.value.data.startswith("resulting state of ")
    assert network._promises == {}


async def test_local_other_400_keeps_server_error() -> None:
    network = LocalNetwork(payload_limit=10_000)

    with pytest.raises(ServerError) as caught:
        await network.send(_make_envelope("promise.create", {"id": ""}))

    assert not isinstance(caught.value, PayloadTooLargeError)
    assert caught.value.data == {"error": "id is required"}


async def test_worker_result_over_state_limit_settles_small_rejection() -> None:
    network = LocalNetwork(payload_limit=2_048)
    _make_task(network, "task", "big", [])
    calls: list[int] = []

    def big(ctx: Any) -> str:
        calls.append(1)
        return "x" * 5_000

    worker = Worker(network, "group", "pid")
    worker.register("big", big)

    await worker._execute_task("task", 0)

    promise = await _promise_get(network, "task")
    assert promise is not None
    assert promise.is_rejected
    value = CODEC.decode(promise.value)
    assert value["code"] == PAYLOAD_TOO_LARGE_CODE
    assert value["operation"] == "task.fulfill"
    assert value["limit"] == 2_048
    assert value["limitKind"] == "state"
    assert value["size"] > 2_048
    assert "x" * 5_000 not in json.dumps(value)
    assert calls == [1]


async def test_worker_result_over_transport_limit_settles_small_rejection() -> None:
    error = PayloadTooLargeError(
        "task.fulfill", size=99_999, limit=32_768, limit_kind="transport"
    )
    network = _FailingFulfillNetwork(error)
    _make_task(network, "task", "big", [])
    calls: list[int] = []

    def big(ctx: Any) -> str:
        calls.append(1)
        return "y" * 40_000

    worker = Worker(network, "group", "pid")
    worker.register("big", big)

    await worker._execute_task("task", 0)

    promise = await _promise_get(network, "task")
    assert promise is not None
    assert promise.is_rejected
    value = CODEC.decode(promise.value)
    assert value["code"] == PAYLOAD_TOO_LARGE_CODE
    assert value["operation"] == "task.fulfill"
    assert value["size"] == 99_999
    assert value["limit"] == 32_768
    assert value["limitKind"] == "transport"
    assert _is_payload_too_large_failure(promise.value)
    assert "y" * 40_000 not in json.dumps(value)
    assert network.fulfill_attempts == 2
    assert calls == [1]


async def test_worker_function_payload_error_is_not_retried() -> None:
    network = LocalNetwork()
    _make_task(network, "task", "limited", [])
    calls: list[int] = []
    error = PayloadTooLargeError(
        "promise.create", size=99_999, limit=32_768, limit_kind="transport"
    )

    def limited(ctx: Any) -> None:
        calls.append(1)
        raise error

    worker = Worker(network, "group", "pid")
    worker.register(
        "limited",
        limited,
        retry=ExponentialRetry(
            max_attempts=3, base_delay_ms=1, jitter=False
        ),
    )

    await worker._execute_task("task", 0)

    assert calls == [1]
    promise = await _promise_get(network, "task")
    assert promise is not None
    assert promise.is_rejected
    value = CODEC.decode(promise.value)
    assert value["code"] == PAYLOAD_TOO_LARGE_CODE
    assert value["operation"] == "promise.create"
    assert value["limitKind"] == "transport"


async def test_worker_minimal_rejection_failure_stops_without_retry() -> None:
    error = PayloadTooLargeError(
        "task.fulfill", size=99_999, limit=32_768, limit_kind="transport"
    )
    network = _FailingFulfillNetwork(error, always=True)
    _make_task(network, "task", "big", [])
    calls: list[int] = []

    def big(ctx: Any) -> str:
        calls.append(1)
        return "x" * 40_000

    worker = Worker(network, "group", "pid")
    worker.register("big", big)

    await worker._execute_task("task", 0)

    assert network.fulfill_attempts == 2
    assert calls == [1]
    promise = await _promise_get(network, "task")
    assert promise is not None
    assert promise.is_pending


async def test_worker_failure_over_limit_settles_small_rejection() -> None:
    network = LocalNetwork(payload_limit=2_048)
    _make_task(network, "task", "fail", [])
    calls: list[int] = []

    def fail(ctx: Any) -> None:
        calls.append(1)
        raise RuntimeError("z" * 5_000)

    worker = Worker(network, "group", "pid")
    worker.register("fail", fail)

    await worker._execute_task("task", 0)

    promise = await _promise_get(network, "task")
    assert promise is not None
    assert promise.is_rejected
    value = CODEC.decode(promise.value)
    assert value["code"] == PAYLOAD_TOO_LARGE_CODE
    assert value["operation"] == "task.fulfill"
    assert value["limitKind"] == "state"
    assert "z" * 5_000 not in json.dumps(value)
    assert calls == [1]
