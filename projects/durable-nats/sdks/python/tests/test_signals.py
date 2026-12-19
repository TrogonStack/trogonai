"""Durable signal inbox client, transport, context, and replay tests."""

from __future__ import annotations

import json
from collections import Counter, deque
from typing import Any

import httpx
import pytest

from durable_nats_sdk.codec import JsonCodec
from durable_nats_sdk.connect_network import (
    ConnectNetwork,
    _KIND_TO_ENDPOINT,
    _build_http_body,
    _reconstruct_response,
)
from durable_nats_sdk.context import Context
from durable_nats_sdk.durable import CoroutineEngine, TaskLease
from durable_nats_sdk.errors import (
    signal_error_code,
    signal_error_code_from_message,
)
from durable_nats_sdk.local_network import (
    LocalCapability,
    LocalNetwork,
    UnsupportedLocalOperationError,
)
from durable_nats_sdk.network import (
    MalformedReplyError,
    NatsNetwork,
    Network,
    ServerError,
    UnknownReplyError,
    is_ambiguous_reply,
)
from durable_nats_sdk.replay import replay
from durable_nats_sdk.report import CallKind, NewEffect
from durable_nats_sdk.signals import (
    SignalClient,
    Signals,
)
from durable_nats_sdk.worker import Worker
from durable_nats_sdk.wire import ResponseEnvelope, ResponseHead, VERSION


CODEC = JsonCodec()


def _receipt(**overrides: Any) -> dict[str, Any]:
    value: dict[str, Any] = {
        "inbox": "order-42",
        "signal": "approval",
        "messageId": "m-1",
        "sequence": 1,
        "state": "accepted",
        "payloadHash": "hash",
        "acceptedAt": 10,
        "deliveryCount": 0,
        "generation": 0,
    }
    value.update(overrides)
    return value


class _ScriptedNetwork(Network):
    def __init__(self, *replies: Any) -> None:
        self._replies = deque(replies)
        self.sent: list[Any] = []

    async def send(self, envelope: Any) -> ResponseEnvelope:
        self.sent.append(envelope)
        reply = self._replies.popleft()
        if isinstance(reply, BaseException):
            raise reply
        if isinstance(reply, ResponseEnvelope):
            return reply
        status = reply.get("status", 200)
        data = reply.get("data")
        return ResponseEnvelope(
            kind=envelope.kind,
            head=ResponseHead(
                corrId=envelope.head.corr_id, status=status, version=VERSION
            ),
            data=data,
        )

    async def subscribe(self, subject: str, queue_group: str | None = None) -> Any:
        raise AssertionError("not used")

    async def close(self) -> None:
        return None


class _FakeMsg:
    def __init__(self, data: bytes) -> None:
        self.data = data
        self.headers: dict[str, str] = {}


class _FakeSub:
    def __init__(self, msg: _FakeMsg) -> None:
        self._msg = msg

    async def next_msg(self) -> _FakeMsg:
        return self._msg

    async def unsubscribe(self) -> None:
        return None


class _FakeNats:
    def __init__(self, msg: _FakeMsg) -> None:
        self._msg = msg
        self.published: list[Any] = []

    def new_inbox(self) -> str:
        return "_INBOX.test"

    async def subscribe(self, _subject: str) -> _FakeSub:
        return _FakeSub(self._msg)

    async def publish(
        self, subject: str, payload: bytes, headers: dict[str, str] | None = None
    ) -> None:
        self.published.append((subject, payload, headers))


class _FakeHttpClient:
    def __init__(self, response: httpx.Response) -> None:
        self._response = response
        self.posts: list[tuple[str, Any]] = []

    async def post(self, url: str, json: Any = None) -> httpx.Response:
        self.posts.append((url, json))
        return self._response


def _http_response(status: int, body: Any) -> httpx.Response:
    return httpx.Response(
        status_code=status,
        content=json.dumps(body).encode(),
        headers={"content-type": "application/json"},
    )


def _connect_signals(response: httpx.Response) -> tuple[Signals, _FakeHttpClient]:
    client = _FakeHttpClient(response)
    network = ConnectNetwork(
        LocalNetwork(),  # type: ignore[arg-type]
        "http://engine.test",
        client,  # type: ignore[arg-type]
    )
    return Signals(network, CODEC), client


def _nats_signals(kind: str, status: int, data: Any) -> Signals:
    envelope = {
        "kind": kind,
        "head": {"corrId": "corr", "status": status, "version": VERSION},
        "data": data,
    }
    fake = _FakeNats(_FakeMsg(json.dumps(envelope).encode()))
    return Signals(NatsNetwork(fake, "origin"), CODEC)  # type: ignore[arg-type]


def test_signal_kinds_map_to_connect_signal_service() -> None:
    assert _KIND_TO_ENDPOINT["signal.send"] == ("SignalService", "Send")
    assert _KIND_TO_ENDPOINT["signal.receive"] == ("SignalService", "Receive")
    assert _KIND_TO_ENDPOINT["signal.bind"] == ("SignalService", "Bind")
    assert _KIND_TO_ENDPOINT["signal.receipt"] == ("SignalService", "Receipt")
    assert _KIND_TO_ENDPOINT["signal.close"] == ("SignalService", "Close")


def test_connect_signal_request_bodies() -> None:
    assert _build_http_body(
        "signal.send",
        {
            "inbox": "i",
            "signal": "s",
            "messageId": "m",
            "payload": {"data": "e30"},
            "timeoutAt": 10,
            "generation": 2,
            "inboxCapacity": 4,
            "signalCapacity": 3,
        },
        "origin",
    ) == {
        "origin": "origin",
        "inbox": "i",
        "signal": "s",
        "messageId": "m",
        "payload": {"data": "e30"},
        "timeoutAt": 10,
        "generation": 2,
        "inboxCapacity": 4,
        "signalCapacity": 3,
    }
    assert _build_http_body(
        "signal.receive",
        {
            "inbox": "i",
            "signal": "s",
            "taskId": "t",
            "version": 3,
            "generation": 2,
            "cursor": 1,
            "wait": True,
        },
        "origin",
    ) == {
        "origin": "origin",
        "inbox": "i",
        "signal": "s",
        "taskId": "t",
        "version": 3,
        "generation": 2,
        "cursor": 1,
        "wait": True,
    }
    assert _build_http_body(
        "signal.receive", {"inbox": "i", "signal": "s"}, "origin"
    ) == {
        "origin": "origin",
        "inbox": "i",
        "signal": "s",
        "cursor": 0,
        "wait": False,
    }
    assert _build_http_body(
        "signal.bind",
        {"inbox": "i", "generation": 2, "taskId": "t"},
        "origin",
    ) == {"origin": "origin", "inbox": "i", "generation": 2, "taskId": "t"}
    assert _build_http_body(
        "signal.receipt",
        {"inbox": "i", "signal": "s", "messageId": "m"},
        "origin",
    ) == {"origin": "origin", "inbox": "i", "signal": "s", "messageId": "m"}
    assert _build_http_body("signal.close", {"inbox": "i"}, "origin") == {
        "origin": "origin",
        "inbox": "i",
    }


async def test_client_builds_all_signal_requests() -> None:
    network = _ScriptedNetwork(
        {"data": {"receipt": _receipt(), "duplicate": False, "activeGeneration": 0}},
        {"data": {"message": None, "waiting": False, "activeGeneration": 1}},
        {"data": {"inbox": "i", "activeGeneration": 1, "taskId": "t"}},
        {"data": {"receipt": _receipt(), "activeGeneration": 1}},
        {"data": {"inbox": "i", "state": "terminal"}},
    )
    signals = Signals(network, CODEC)

    await signals.send(
        inbox="i",
        signal="s",
        message_id="m",
        payload={"ok": True},
        timeout_at=10,
        generation=2,
        inbox_capacity=4,
        signal_capacity=3,
    )
    await signals.receive(
        inbox="i",
        signal="s",
        task_id="t",
        version=3,
        generation=2,
        cursor=1,
        wait=True,
    )
    await signals.bind(inbox="i", generation=2, task_id="t")
    await signals.receipt(inbox="i", signal="s", message_id="m")
    await signals.close(inbox="i")

    assert [envelope.kind for envelope in network.sent] == [
        "signal.send",
        "signal.receive",
        "signal.bind",
        "signal.receipt",
        "signal.close",
    ]
    assert network.sent[0].data == {
        "inbox": "i",
        "signal": "s",
        "messageId": "m",
        "payload": {"data": "eyJvayI6dHJ1ZX0"},
        "timeoutAt": 10,
        "generation": 2,
        "inboxCapacity": 4,
        "signalCapacity": 3,
    }
    assert network.sent[1].data == {
        "inbox": "i",
        "signal": "s",
        "taskId": "t",
        "version": 3,
        "generation": 2,
        "cursor": 1,
        "wait": True,
    }


async def test_send_and_receipt_normalize_proto_int64_strings() -> None:
    wire_receipt = _receipt(
        sequence="7",
        acceptedAt="10",
        deliveredAt="11",
        timeoutAt="12",
        deliveryCount="2",
        generation="3",
    )
    network = _ScriptedNetwork(
        {
            "data": {
                "receipt": wire_receipt,
                "duplicate": False,
                "activeGeneration": "3",
            }
        },
        {"data": {"receipt": wire_receipt, "activeGeneration": "3"}},
    )
    signals = Signals(network, CODEC)

    sent = await signals.send(inbox="i", signal="s", message_id="m")
    receipt = await signals.receipt(inbox="i", signal="s", message_id="m")

    assert sent.receipt.sequence == 7
    assert sent.receipt.accepted_at == 10
    assert sent.receipt.delivered_at == 11
    assert sent.receipt.timeout_at == 12
    assert sent.receipt.delivery_count == 2
    assert sent.receipt.generation == 3
    assert sent.active_generation == 3
    assert receipt.receipt.sequence == 7
    assert receipt.active_generation == 3


def test_connect_reconstructs_signal_receipts_and_deliveries() -> None:
    send = _reconstruct_response(
        "signal.send",
        "corr",
        {
            "receipt": _receipt(sequence="2", generation="4"),
            "duplicate": False,
            "activeGeneration": "4",
        },
        {},
    )
    assert send.data["receipt"]["sequence"] == 2
    assert send.data["receipt"]["generation"] == 4
    assert send.data["activeGeneration"] == 4

    receive = _reconstruct_response(
        "signal.receive",
        "corr",
        {
            "message": {
                "receipt": _receipt(
                    sequence="2", state="delivered", deliveryCount="1"
                ),
                "payload": {"data": "eyJvayI6dHJ1ZX0", "headers": {}},
            },
            "waiting": False,
            "replay": False,
            "activeGeneration": "4",
        },
        {},
    )
    assert receive.data["message"]["sequence"] == 2
    assert receive.data["message"]["deliveryCount"] == 1
    assert receive.data["message"]["payload"] == {"data": "eyJvayI6dHJ1ZX0"}
    assert receive.data["activeGeneration"] == 4


async def test_receive_decodes_payload_and_replay_state() -> None:
    replies = [
        {
            "data": {
                "message": {
                    **_receipt(state="delivered", deliveryCount=1),
                    "payload": {"data": "eyJvayI6dHJ1ZX0"},
                },
                "waiting": False,
                "replay": False,
                "activeGeneration": 1,
            }
        },
        {
            "data": {
                "message": {
                    "receipt": _receipt(state="delivered", deliveryCount=1),
                    "payload": {"data": "eyJvayI6dHJ1ZX0"},
                },
                "waiting": False,
                "replay": True,
                "activeGeneration": 1,
            }
        },
    ]
    signals = Signals(_ScriptedNetwork(*replies), CODEC)

    first = await signals.receive(inbox="i", signal="s", generation=1, cursor=0)
    replay = await signals.receive(inbox="i", signal="s", generation=1, cursor=0)

    assert first.message is not None
    assert first.message.payload == {"ok": True}
    assert first.message.receipt.delivery_count == 1
    assert first.replay is False
    assert replay.replay is True
    assert replay.message is not None
    assert replay.message.receipt.delivery_count == 1


@pytest.mark.parametrize(
    ("operation", "status", "data", "code"),
    [
        ("send", 409, {"code": "conflict", "message": "different", "receipt": _receipt()}, "conflict"),
        ("send", 410, {"code": "expired", "message": "deadline"}, "expired"),
        ("send", 409, {"code": "workflow_finished", "message": "terminal"}, "workflow_finished"),
        ("send", 409, {"code": "generation_closed", "message": "closed", "activeGeneration": 3}, "generation_closed"),
        ("send", 429, {"code": "inbox_full", "message": "full", "retryable": True}, "inbox_full"),
        ("receipt", 404, "not found", None),
        ("bind", 409, {"code": "conflict", "message": "bound elsewhere"}, "conflict"),
        ("bind", 409, {"code": "generation_closed", "message": "closed"}, "generation_closed"),
        ("bind", 409, {"code": "workflow_finished", "message": "terminal"}, "workflow_finished"),
        ("receive", 409, {"code": "workflow_finished", "message": "terminal"}, "workflow_finished"),
        ("receive", 409, {"code": "generation_closed", "message": "closed"}, "generation_closed"),
        ("close", 404, "not found", None),
    ],
)
async def test_nats_signal_refusals_keep_engine_status_and_data(
    operation: str, status: int, data: Any, code: str | None
) -> None:
    signals = _nats_signals(f"signal.{operation}", status, data)

    with pytest.raises(ServerError) as caught:
        if operation == "send":
            await signals.send(inbox="i", signal="s", message_id="m")
        elif operation == "receive":
            await signals.receive(inbox="i", signal="s")
        elif operation == "bind":
            await signals.bind(inbox="i", generation=1, task_id="t")
        elif operation == "receipt":
            await signals.receipt(inbox="i", signal="s", message_id="m")
        else:
            await signals.close(inbox="i")

    error = caught.value
    assert not isinstance(error, UnknownReplyError)
    assert not is_ambiguous_reply(error)
    assert error.status == status
    assert signal_error_code(error) == code
    if code is not None:
        assert error.data["code"] == code
    if code == "conflict" and operation == "send":
        assert error.data["receipt"]["sequence"] == 1
    if code == "generation_closed" and operation == "send":
        assert error.data["activeGeneration"] == 3
    if code == "inbox_full":
        assert error.data["retryable"] is True


@pytest.mark.parametrize(
    ("operation", "http_status", "connect_code", "message", "status", "code"),
    [
        ("send", 400, "failed_precondition", "signal.send failed: expired: deadline passed", 410, "expired"),
        ("send", 409, "already_exists", "signal.send failed: conflict: payload differs", 409, "conflict"),
        ("send", 409, "already_exists", "signal.send failed: workflow_finished: terminal", 409, "workflow_finished"),
        ("send", 409, "already_exists", "signal.send failed: generation_closed: closed", 409, "generation_closed"),
        ("send", 429, "resource_exhausted", "signal.send failed: inbox_full: full", 429, "inbox_full"),
        ("receipt", 404, "not_found", "signal.receipt failed: not found", 404, None),
        ("bind", 409, "already_exists", "signal.bind failed: conflict: bound elsewhere", 409, "conflict"),
        ("bind", 409, "already_exists", "signal.bind failed: generation_closed: closed", 409, "generation_closed"),
        ("bind", 409, "already_exists", "signal.bind failed: workflow_finished: terminal", 409, "workflow_finished"),
    ],
)
async def test_connect_signal_refusals_keep_engine_status_and_data(
    operation: str,
    http_status: int,
    connect_code: str,
    message: str,
    status: int,
    code: str | None,
) -> None:
    signals, _ = _connect_signals(
        _http_response(http_status, {"code": connect_code, "message": message})
    )

    with pytest.raises(ServerError) as caught:
        if operation == "send":
            await signals.send(inbox="i", signal="s", message_id="m")
        elif operation == "bind":
            await signals.bind(inbox="i", generation=1, task_id="t")
        else:
            await signals.receipt(inbox="i", signal="s", message_id="m")

    error = caught.value
    assert not isinstance(error, UnknownReplyError)
    assert error.status == status
    assert signal_error_code(error) == code


async def test_connect_prefers_typed_signal_details_over_message() -> None:
    signals, _ = _connect_signals(
        _http_response(
            409,
            {
                "code": "already_exists",
                "message": "formatted text that must not be needed",
                "details": [
                    {
                        "type": "durable_nats.v1.SignalErrorDetail",
                        "value": (
                            "Cghjb25mbGljdBIRZGlmZmVyZW50IHBheWxvYWQaMQoFaW5ib3gS"
                            "CGFwcHJvdmFsGgNtLTEgByoIYWNjZXB0ZWQyBGhhc2g4pA1Ae1AAWAIgASgD"
                            "MgZ0YXNrLWE"
                        ),
                    }
                ],
            },
        )
    )

    with pytest.raises(ServerError) as caught:
        await signals.send(inbox="i", signal="s", message_id="m")

    error = caught.value
    assert error.status == 409
    assert error.data["code"] == "conflict"
    assert error.data["message"] == "different payload"
    assert error.data["receipt"] == {
        "inbox": "inbox",
        "signal": "approval",
        "messageId": "m-1",
        "sequence": 7,
        "state": "accepted",
        "payloadHash": "hash",
        "timeoutAt": 1700,
        "acceptedAt": 123,
        "deliveryCount": 0,
        "generation": 2,
    }
    assert error.data["retryable"] is True
    assert error.data["activeGeneration"] == 3
    assert error.data["taskId"] == "task-a"
    assert signal_error_code(error) == "conflict"


async def test_connect_prefers_signal_debug_data_over_message() -> None:
    signals, _ = _connect_signals(
        _http_response(
            429,
            {
                "code": "resource_exhausted",
                "message": "formatted text that must not be needed",
                "details": [
                    {
                        "type": (
                            "type.googleapis.com/durable_nats.v1.SignalErrorDetail"
                        ),
                        "debug": {
                            "code": "inbox_full",
                            "message": "full",
                            "retryable": True,
                            "activeGeneration": 2,
                        },
                    }
                ],
            },
        )
    )

    with pytest.raises(ServerError) as caught:
        await signals.send(inbox="i", signal="s", message_id="m")

    error = caught.value
    assert error.status == 429
    assert error.data == {
        "code": "inbox_full",
        "message": "full",
        "retryable": True,
        "activeGeneration": 2,
    }
    assert signal_error_code(error) == "inbox_full"


@pytest.mark.parametrize(
    "body", ["<html>Bad Gateway</html>", "null", "[]", '{"code": [], "message": "bad"}']
)
async def test_malformed_signal_error_is_ambiguous(body: str) -> None:
    signals, _ = _connect_signals(httpx.Response(502, text=body))

    with pytest.raises(UnknownReplyError) as caught:
        await signals.send(inbox="i", signal="s", message_id="m")

    assert caught.value.status == 502
    assert is_ambiguous_reply(caught.value)


async def test_connect_rejects_signal_detail_with_an_unrelated_status() -> None:
    signals, _ = _connect_signals(
        _http_response(
            500,
            {
                "code": "internal",
                "message": "internal failure",
                "details": [
                    {
                        "type": "durable_nats.v1.SignalErrorDetail",
                        "debug": {"code": "conflict", "message": "wrong status"},
                    }
                ],
            },
        )
    )

    with pytest.raises(UnknownReplyError) as caught:
        await signals.send(inbox="i", signal="s", message_id="m")

    assert caught.value.status == 500
    assert is_ambiguous_reply(caught.value)


async def test_connect_rejects_mismatched_connect_code_and_http_status() -> None:
    signals, _ = _connect_signals(
        _http_response(
            400,
            {
                "code": "already_exists",
                "message": "signal.send failed: conflict: payload differs",
            },
        )
    )

    with pytest.raises(UnknownReplyError) as caught:
        await signals.send(inbox="i", signal="s", message_id="m")

    assert caught.value.status == 400
    assert is_ambiguous_reply(caught.value)


async def test_connect_rejects_unknown_connect_code() -> None:
    signals, _ = _connect_signals(
        _http_response(
            400,
            {"code": "future_code", "message": "signal.send failed: conflict: x"},
        )
    )

    with pytest.raises(UnknownReplyError) as caught:
        await signals.send(inbox="i", signal="s", message_id="m")

    assert caught.value.code == "future_code"


async def test_connect_rejects_unknown_engine_signal_code() -> None:
    signals, _ = _connect_signals(
        _http_response(
            409,
            {
                "code": "already_exists",
                "message": "signal.send failed: future_code: detail",
            },
        )
    )

    with pytest.raises(UnknownReplyError) as caught:
        await signals.send(inbox="i", signal="s", message_id="m")

    assert caught.value.code == "future_code"


def test_signal_code_requires_a_signal_operation_message_prefix() -> None:
    assert (
        signal_error_code_from_message("signal.send failed: conflict: differs")
        == "conflict"
    )
    assert (
        signal_error_code_from_message(
            "task.acquire failed: conflict: stale version"
        )
        is None
    )
    assert signal_error_code_from_message("lookup: expired: cache entry") is None


@pytest.mark.parametrize("transport", ["nats", "connect"])
async def test_send_success_without_receipt_is_malformed(transport: str) -> None:
    if transport == "nats":
        signals = _nats_signals(
            "signal.send", 200, {"duplicate": False, "activeGeneration": 0}
        )
    else:
        signals, _ = _connect_signals(
            _http_response(200, {"duplicate": False, "activeGeneration": 0})
        )

    with pytest.raises(MalformedReplyError) as caught:
        await signals.send(inbox="i", signal="s", message_id="m")

    assert caught.value.retryable is False
    assert is_ambiguous_reply(caught.value)


@pytest.mark.parametrize("transport", ["nats", "connect"])
async def test_receipt_success_without_receipt_is_malformed(transport: str) -> None:
    if transport == "nats":
        signals = _nats_signals(
            "signal.receipt", 200, {"activeGeneration": 0}
        )
    else:
        signals, _ = _connect_signals(
            _http_response(200, {"activeGeneration": 0})
        )

    with pytest.raises(MalformedReplyError):
        await signals.receipt(inbox="i", signal="s", message_id="m")


@pytest.mark.parametrize(
    "message",
    [
        pytest.param(..., id="missing"),
        pytest.param(42, id="not-an-object"),
        pytest.param({"payload": {}}, id="missing-receipt"),
    ],
)
async def test_receive_success_requires_null_or_valid_message(message: Any) -> None:
    data: dict[str, Any] = {"waiting": False, "activeGeneration": 1}
    if message is not ...:
        data["message"] = message
    signals = Signals(_ScriptedNetwork({"data": data}), CODEC)

    with pytest.raises(MalformedReplyError):
        await signals.receive(inbox="i", signal="s")


class _SignalNetwork(LocalNetwork):
    def __init__(self) -> None:
        super().__init__()
        self.signal_requests: list[Any] = []
        self.signal_replies: list[ResponseEnvelope] = []
        self.kinds: list[str] = []

    async def send(self, envelope: Any) -> ResponseEnvelope:
        self.kinds.append(envelope.kind)
        if envelope.kind.startswith("signal."):
            self.signal_requests.append(envelope)
            return self.signal_replies.pop(0)
        return await super().send(envelope)


async def test_context_helpers_use_the_current_lease() -> None:
    network = _SignalNetwork()
    network.signal_replies = [
        ResponseEnvelope(
            kind="signal.bind",
            head=ResponseHead(corrId="c", status=200, version=VERSION),
            data={"inbox": "i", "activeGeneration": 2, "taskId": "task"},
        ),
        ResponseEnvelope(
            kind="signal.receive",
            head=ResponseHead(corrId="c", status=200, version=VERSION),
            data={"message": None, "waiting": False, "activeGeneration": 2},
        ),
    ]
    engine = CoroutineEngine(
        network=network,
        codec=CODEC,
        registry={},
        task_id="task",
        pid="pid",
        lease=TaskLease("task", 7),
    )

    def workflow(ctx: Context) -> Any:
        bound = yield ctx.signal_bind("i", 2)
        received = yield ctx.signal_receive(
            "i", "s", generation=2, cursor=0
        )
        return bound, received

    bound, received = await engine.run(workflow, (), {})

    assert bound.task_id == "task"
    assert received.waiting is False
    assert network.signal_requests[0].data == {
        "inbox": "i",
        "generation": 2,
        "taskId": "task",
    }
    assert network.signal_requests[1].data == {
        "inbox": "i",
        "signal": "s",
        "taskId": "task",
        "version": 7,
        "generation": 2,
        "cursor": 0,
        "wait": False,
    }


@pytest.mark.parametrize("generation", [0, -1, True, "2"])
async def test_client_refuses_invalid_generations_without_sending(
    generation: Any,
) -> None:
    network = _ScriptedNetwork()
    signals = Signals(network, CODEC)

    with pytest.raises(ValueError, match="positive integer"):
        await signals.bind(inbox="i", generation=generation, task_id="t")
    with pytest.raises(ValueError, match="positive integer"):
        await signals.receive(inbox="i", signal="s", generation=generation)
    assert network.sent == []


@pytest.mark.parametrize("generation", [0, -1, True, "2"])
def test_context_signal_helpers_refuse_invalid_generations(generation: Any) -> None:
    ctx = Context("task")

    with pytest.raises(ValueError, match="positive integer"):
        ctx.signal_bind("i", generation)
    with pytest.raises(ValueError, match="positive integer"):
        ctx.signal_receive("i", "s", generation=generation, cursor=0)


async def test_waiting_receive_does_not_send_task_suspend_from_worker() -> None:
    network = _SignalNetwork()
    network.signal_replies = [
        ResponseEnvelope(
            kind="signal.receive",
            head=ResponseHead(corrId="c", status=200, version=VERSION),
            data={
                "message": None,
                "waiting": True,
                "replay": False,
                "activeGeneration": 1,
            },
        )
    ]
    from durable_nats_sdk.network import worker_address

    from tests.test_retry import _make_task

    group = "signals"
    _make_task(
        network,
        "task",
        "waiting",
        [],
        tags={"workflow:target": worker_address(group)},
    )
    worker = Worker(network, group, "pid")

    def waiting(ctx: Context) -> Any:
        return (
            yield ctx.signal_receive(
                "inbox", "approval", generation=1, cursor=0, wait=True
            )
        )

    worker.register("waiting", waiting)
    await worker._execute_task("task", 0)

    assert "signal.receive" in network.kinds
    assert "task.suspend" not in network.kinds
    assert "task.fulfill" not in network.kinds


@pytest.mark.parametrize("operation", ["signal_bind", "signal_receive"])
async def test_replay_halts_at_signal_calls_without_sending(operation: str) -> None:
    network = _CountingNetwork()
    from durable_nats_sdk.durable import _promise_create

    await _promise_create(
        network,
        CODEC,
        "root",
        {"func": "workflow", "args": [], "kwargs": {}},
        tags={"workflow:fn": "workflow"},
    )

    def workflow(ctx: Context) -> Any:
        if operation == "signal_bind":
            return (yield ctx.signal_bind("inbox", 1))
        return (yield ctx.signal_receive("inbox", "approval", generation=1))

    report = await replay(network, {"workflow": workflow}, "root")

    assert isinstance(report.outcome, NewEffect)
    assert report.outcome.kind is (
        CallKind.SIGNAL_BIND if operation == "signal_bind" else CallKind.SIGNAL_RECEIVE
    )
    assert not any(kind.startswith("signal.") for kind in network.provider_calls)


class _CountingNetwork(LocalNetwork):
    def __init__(self) -> None:
        super().__init__()
        self.provider_calls: Counter[str] = Counter()

    async def send(self, envelope: Any) -> Any:
        self.provider_calls[envelope.kind] += 1
        return await super().send(envelope)


async def test_local_signal_operations_are_typed_unsupported() -> None:
    signals = SignalClient(LocalNetwork(), CODEC)

    with pytest.raises(UnsupportedLocalOperationError) as caught:
        await signals.send(inbox="i", signal="s", message_id="m")

    assert caught.value.operation == "signal.send"
    assert caught.value.capability is LocalCapability.SIGNAL_SEND
