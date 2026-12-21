"""Check the Python SDK against the shared engine error decision table.

The fixture is the language-neutral contract. Each entry is replayed through
the real transport and worker code paths, and the observable outcome is
mapped back to the table's decision vocabulary. Expectations must cover the
fixture exactly: a new entry or a removed entry fails this file.
"""

from __future__ import annotations

import asyncio
import json
import os
import re
from dataclasses import dataclass, replace
from pathlib import Path
from typing import Any

import httpx
import pytest

from durable_nats_sdk.codec import JsonCodec
from durable_nats_sdk.connect_network import ConnectNetwork
from durable_nats_sdk.durable import CoroutineEngine, TaskLease
from durable_nats_sdk.errors import SuspendRefusedError
from durable_nats_sdk.local_network import LocalNetwork
from durable_nats_sdk.network import (
    MalformedReplyError,
    NatsNetwork,
    Network,
    ServerError,
    UnknownReplyError,
    is_infrastructure_error,
)
from durable_nats_sdk.wire import VERSION, Envelope, Head
from durable_nats_sdk.worker import Worker, _heartbeat_loop
from tests.test_retry import _make_task

_FIXTURE_ENV = "DURABLE_ERROR_DECISIONS_FIXTURE"
_DEFAULT_FIXTURE = (
    Path(__file__).resolve().parents[3] / "conformance" / "errors" / "decisions.json"
)


def _load_fixture() -> dict[str, Any]:
    path = Path(os.environ.get(_FIXTURE_ENV, _DEFAULT_FIXTURE))
    if not path.is_file():
        pytest.fail(f"error decision fixture is missing: {path}", pytrace=False)
    try:
        return json.loads(path.read_text())
    except (OSError, json.JSONDecodeError) as exc:
        pytest.fail(f"error decision fixture is unreadable: {path}: {exc}", pytrace=False)


_FIXTURE = _load_fixture()
_ENTRIES = {entry["id"]: entry for entry in _FIXTURE["entries"]}


def _signal_data_code(entry: dict[str, Any]) -> str | None:
    described = entry.get("sdk_errors", {}).get("python", "")
    match = re.search(r"data\.code ([A-Za-z0-9_]+)", described)
    return match.group(1) if match is not None else None


@dataclass(frozen=True)
class Observed:
    """What the SDK surfaced, in terms a reader can compare to the table."""

    outcome: str
    status: int | None = None
    code: str | None = None
    follow_up: str = "gives_up"
    retryable: bool = False
    reason: str | None = None


@dataclass(frozen=True)
class EntryExpectation:
    nats: Observed | None
    http: Observed | None


def _decision_for(observed: Observed) -> str:
    """Map an SDK outcome to the fixture's safe-action vocabulary."""
    if (
        observed.outcome == "server_error"
        and observed.status == 409
        and observed.reason == "version_mismatch"
    ):
        return "correct_request"
    if observed.code in {"expired", "generation_closed"}:
        return "correct_request"
    if observed.outcome == "server_error":
        if observed.status in (400, 401, 403, 422, 501):
            return "correct_request"
        if observed.status in (404, 409):
            return "reconcile"
        if observed.status in (0, 408, 429, 500, 503):
            return "retry_same_identity"
        return "reconcile"
    if observed.outcome == "unknown_reply":
        return "reconcile"
    if observed.outcome == "timeout":
        return "reconcile"
    if observed.outcome == "connect_error":
        return "retry_same_identity"
    if observed.outcome == "malformed_reply":
        return "retry_same_identity" if observed.retryable else "reconcile"
    if observed.outcome == "suspend_refused":
        return "reconcile"
    if observed.outcome == "worker_rejected":
        return "stop"
    if observed.outcome == "decode_error":
        return "park"
    if observed.outcome == "ok":
        return "reconcile" if observed.follow_up == "reconciles" else "stop"
    raise AssertionError(f"unmapped SDK outcome: {observed}")


def _decision_matches_fixture(entry: dict[str, Any], observed: Observed) -> bool:
    return _decision_for(observed) == entry["safe_action"]


class _FakeMsg:
    def __init__(self, data: bytes, headers: dict[str, str] | None = None) -> None:
        self.data = data
        self.headers = headers or {}


class _FakeSub:
    def __init__(
        self,
        reply: _FakeMsg | None,
        error: BaseException | None,
    ) -> None:
        self._reply = reply
        self._error = error

    async def next_msg(self) -> _FakeMsg:
        if self._error is not None:
            raise self._error
        assert self._reply is not None
        return self._reply

    async def unsubscribe(self) -> None:
        return None


class _FakeNats:
    def __init__(
        self,
        reply: _FakeMsg | None,
        error: BaseException | None = None,
    ) -> None:
        self._reply = reply
        self._error = error
        self.published: list[tuple[str, bytes, dict[str, str] | None]] = []

    def new_inbox(self) -> str:
        return "_INBOX.test"

    async def subscribe(self, _subject: str) -> _FakeSub:
        return _FakeSub(self._reply, self._error)

    async def publish(
        self,
        subject: str,
        payload: bytes,
        headers: dict[str, str] | None = None,
    ) -> None:
        self.published.append((subject, payload, headers))


class _FakeHttpClient:
    def __init__(
        self,
        response: httpx.Response | None = None,
        error: BaseException | None = None,
        delay: float = 0,
    ) -> None:
        self._response = response
        self._error = error
        self._delay = delay
        self.posts: list[tuple[str, Any]] = []

    async def post(self, url: str, json: Any = None) -> httpx.Response:
        self.posts.append((url, json))
        if self._delay:
            await asyncio.sleep(self._delay)
        if self._error is not None:
            raise self._error
        assert self._response is not None
        return self._response


class _HybridNetwork(Network):
    """Route one request kind through a transport, the rest through a local engine."""

    def __init__(
        self,
        target_kind: str,
        transport: Network,
        fallback: LocalNetwork,
    ) -> None:
        self._target_kind = target_kind
        self._transport = transport
        self._fallback = fallback
        self.sent: list[str] = []
        self.release_calls = 0

    async def send(self, envelope: Envelope) -> Any:
        self.sent.append(envelope.kind)
        if envelope.kind == "task.release":
            self.release_calls += 1
        if envelope.kind == self._target_kind:
            return await self._transport.send(envelope)
        return await self._fallback.send(envelope)

    async def subscribe(self, subject: str, queue_group: str | None = None) -> Any:
        return await self._fallback.subscribe(subject, queue_group)

    async def close(self) -> None:
        await self._fallback.close()


def _envelope(kind: str, data: dict[str, Any]) -> Envelope:
    return Envelope(
        kind=kind,
        head=Head(corrId="", version=VERSION, **{"workflow:origin": "origin"}),
        data=data,
    )


def _corrupt_promise(promise_id: str) -> dict[str, Any]:
    return {
        "id": promise_id,
        "state": "pending",
        "param": {"data": "bm90IGpzb24"},
        "value": {},
        "tags": {},
        "timeoutAt": 1,
        "createdAt": 1,
    }


def _nats_wire(entry: dict[str, Any]) -> tuple[_FakeMsg | None, BaseException | None]:
    spec = entry["nats"]
    if spec is None:
        return None, None
    if spec.get("reply") == "none":
        return None, asyncio.TimeoutError()
    if "status_header" in spec:
        headers = {
            "Status": str(spec["status_header"]),
            "Description": spec.get("description", ""),
        }
        return _FakeMsg(b"", headers), None

    data_shape = spec.get("data_shape")
    if data_shape == "string":
        data: Any = "bad request"
    elif entry["id"] == "corrupt_payload_value_decode":
        data = {"promise": _corrupt_promise("corrupt-nats")}
    elif data_shape == "connect_error":
        data = {"message": f"fixture {entry['id']}"}
        code = _signal_data_code(entry)
        reason = spec.get("data_reason")
        if code is not None:
            data["code"] = code
        if reason is not None:
            data["reason"] = reason
            data.setdefault("code", reason)
    elif entry["id"].startswith(("signal_", "cancel_")):
        code = _signal_data_code(entry)
        data = (
            {"code": code, "message": f"{entry['operation']} failed: {code}"}
            if code is not None
            else "not found"
        )
    else:
        data = {}
    envelope = {
        "kind": spec.get("kind", ""),
        "head": {
            "corrId": spec.get("corrId", "corr"),
            "status": spec["status"],
            "version": VERSION,
        },
        "data": data,
    }
    return _FakeMsg(json.dumps(envelope).encode()), None


def _http_response(status: int, body: Any) -> httpx.Response:
    return httpx.Response(
        status_code=status,
        content=json.dumps(body).encode(),
        headers={"content-type": "application/json"},
    )


def _http_wire(entry: dict[str, Any]) -> tuple[httpx.Response | None, BaseException | None, float]:
    spec = entry["http"]
    if spec is None:
        return None, None, 0
    if spec.get("reply") == "none":
        return None, None, 1
    if spec.get("error") == "connection_refused":
        return None, httpx.ConnectError("connection refused"), 0

    status = spec["status"]
    if status >= 400:
        if entry["id"].startswith(("signal_", "cancel_")):
            code = _signal_data_code(entry)
            message = (
                f"{entry['operation']} failed: {code}: fixture {entry['id']}"
                if code is not None
                else f"{entry['operation']} failed: fixture {entry['id']}"
            )
        else:
            message = spec.get("message_prefix", "") + "error"
        return (
            _http_response(status, {"code": spec.get("code"), "message": message}),
            None,
            0,
        )
    if entry["id"] == "corrupt_payload_value_decode":
        body = {"promise": _corrupt_promise("corrupt-http")}
    elif entry["id"] == "lease_conflict_heartbeat":
        body = {"status": 200}
    else:
        body = {}
    return _http_response(status, body), None, 0


def _nats_transport(entry: dict[str, Any]) -> tuple[NatsNetwork, _FakeNats]:
    reply, error = _nats_wire(entry)
    fake = _FakeNats(reply, error)
    return NatsNetwork(fake, "origin"), fake


def _http_transport(
    entry: dict[str, Any],
    fallback: LocalNetwork | None = None,
) -> tuple[ConnectNetwork, _FakeHttpClient]:
    response, error, delay = _http_wire(entry)
    client = _FakeHttpClient(response, error, delay)
    inner = fallback if fallback is not None else LocalNetwork()
    network = ConnectNetwork(
        inner,  # type: ignore[arg-type]
        "http://engine.test",
        client,  # type: ignore[arg-type]
        request_timeout=0.001 if delay else 30.0,
    )
    return network, client


def _observe(error: BaseException) -> Observed:
    if isinstance(error, UnknownReplyError):
        return Observed("unknown_reply", status=error.status, code=error.code)
    if isinstance(error, MalformedReplyError):
        return Observed(
            "malformed_reply",
            follow_up="retries_same_identity" if error.retryable else "gives_up",
            retryable=error.retryable,
        )
    if isinstance(error, SuspendRefusedError):
        return Observed("suspend_refused", status=error.status)
    if isinstance(error, ServerError):
        return Observed(
            "server_error",
            status=error.status,
            reason=_error_reason(error),
        )
    if isinstance(error, (TimeoutError, asyncio.TimeoutError)):
        return Observed("timeout")
    if isinstance(error, httpx.TransportError):
        return Observed("connect_error")
    if isinstance(error, json.JSONDecodeError):
        return Observed("decode_error")
    raise AssertionError(f"unexpected exception: {type(error).__name__}: {error}")


def _error_reason(error: BaseException) -> str | None:
    data = getattr(error, "data", None)
    if isinstance(data, dict):
        reason = data.get("reason")
        if isinstance(reason, str):
            return reason
    return None


def _observe_signal(error: BaseException) -> Observed:
    observed = _observe(error)
    data = getattr(error, "data", None)
    if isinstance(data, dict) and isinstance(data.get("code"), str):
        return replace(observed, code=data["code"])
    return observed


def _signal_request_data(entry: dict[str, Any]) -> dict[str, Any]:
    operation = entry["operation"]
    if operation == "signal.send":
        return {
            "inbox": "inbox",
            "signal": "signal",
            "messageId": "message",
            "payload": {},
        }
    if operation == "signal.receipt":
        return {"inbox": "inbox", "signal": "signal", "messageId": "message"}
    if operation == "signal.bind":
        return {"inbox": "inbox", "generation": 1, "taskId": "task"}
    raise AssertionError(f"not a signal operation: {operation}")


def _cancel_request_data(entry: dict[str, Any]) -> dict[str, Any]:
    operation = entry["operation"]
    if operation == "cancel.request":
        return {
            "id": "run",
            "cancelId": "cancel",
            "reason": {"version": 1, "code": "stop", "detail": ""},
        }
    if operation == "cancel.get":
        return {"id": "run"}
    if operation == "cancel.ack":
        return {
            "id": "run",
            "pid": "pid",
            "version": 1,
            "effect": {"certainty": "none"},
            "cleanup": {"outcome": "completed"},
        }
    if operation == "cancel.reconcile":
        return {"id": "run", "outcome": "no_effect", "evidence": ""}
    if operation == "promise.create":
        return {
            "id": "run.0",
            "timeoutAt": 1,
            "param": {},
            "tags": {"workflow:parent": "run"},
        }
    if operation == "task.create":
        return {
            "pid": "pid",
            "ttl": 1000,
            "action": {
                "kind": "promise.create",
                "head": {"corrId": "", "version": VERSION},
                "data": {
                    "id": "run.0",
                    "timeoutAt": 1,
                    "param": {},
                    "tags": {"workflow:parent": "run"},
                },
            },
        }
    raise AssertionError(f"not a cancel operation: {operation}")


async def _cancel_probe(entry: dict[str, Any], transport: str) -> Observed:
    if transport == "nats":
        network, _ = _nats_transport(entry)
        try:
            await network.send(
                _envelope(entry["operation"], _cancel_request_data(entry))
            )
        except Exception as exc:
            return _observe_signal(exc)
        return Observed("ok")

    # ConnectNetwork routes only the kinds it knows, and this SDK has no
    # cancel API yet. A raw caller uses HTTP directly, so exercise the fake
    # Connect endpoint the same way.
    response, error, _ = _http_wire(entry)
    if error is not None:
        return _observe(error)
    assert response is not None
    client = _FakeHttpClient(response)
    sent = await client.post(
        "http://engine.test/raw", json=_cancel_request_data(entry)
    )
    if sent.status_code >= 400:
        body = sent.json()
        message = body.get("message", "") if isinstance(body, dict) else ""
        match = re.search(r"failed: ([a-z][a-z0-9_]*): ", message)
        return Observed(
            "server_error",
            status=sent.status_code,
            code=match.group(1) if match is not None else None,
        )
    return Observed("ok")


async def _signal_probe(entry: dict[str, Any], transport: str) -> Observed:
    if transport == "nats":
        network, _ = _nats_transport(entry)
    else:
        network, _ = _http_transport(entry)
    from durable_nats_sdk.signals import SignalClient

    signals = SignalClient(network, JsonCodec())
    operation = entry["operation"]
    try:
        if operation == "signal.send":
            await signals.send(
                inbox="inbox",
                signal="signal",
                message_id="message",
                payload={},
            )
        elif operation == "signal.receipt":
            await signals.receipt(
                inbox="inbox", signal="signal", message_id="message"
            )
        elif operation == "signal.bind":
            await signals.bind(inbox="inbox", generation=1, task_id="task")
        else:
            raise AssertionError(f"not a signal operation: {operation}")
    except Exception as exc:
        return _observe_signal(exc)
    return Observed("ok")


async def _client_probe(entry: dict[str, Any], transport: str) -> Observed:
    if transport == "nats":
        network, _ = _nats_transport(entry)
    else:
        network, _ = _http_transport(entry)
    from durable_nats_sdk.client import Promises

    promises = Promises(network, JsonCodec())
    operation = entry["operation"]
    try:
        if entry["id"] == "malformed_input_envelope":
            await network.send(_envelope("promise.get", {"id": "p"}))
        elif operation == "promise.settle":
            await promises.resolve("p", {"ok": True})
        elif operation == "promise.create":
            await promises.create("p", param={"x": 1})
        elif operation == "promise.get":
            await promises.get("p")
        elif operation == "task.acquire":
            await network.send(
                _envelope(
                    "task.acquire",
                    {"id": "p", "version": 1, "pid": "pid", "ttl": 1000},
                )
            )
        else:
            await network.send(_envelope("promise.get", {"id": "p"}))
    except Exception as exc:
        return _observe(exc)
    return Observed("ok")


async def _suspend_probe(entry: dict[str, Any], transport: str) -> Observed:
    if transport == "nats":
        network, _ = _nats_transport(entry)
    else:
        network, _ = _http_transport(entry)
    engine = CoroutineEngine(
        network=network,
        codec=JsonCodec(),
        registry={},
        task_id="task",
        pid="pid",
        lease=TaskLease("task", 1),
    )
    try:
        await engine._suspend_on("child")
    except Exception as exc:
        return _observe(exc)
    return Observed("ok")


async def _deliver_while_released(
    worker: Worker,
    network: _HybridNetwork,
    task_id: str,
    max_deliveries: int = 4,
) -> int:
    """Simulate engine redelivery whenever the SDK releases the task."""
    deliveries = 0
    while deliveries < max_deliveries:
        version = network._fallback._tasks[task_id]["version"]
        releases_before = network.release_calls
        try:
            await worker._execute_task(task_id, version)
        except Exception:
            pass
        deliveries += 1
        if network.release_calls == releases_before:
            break
    return deliveries


def _worker_network(
    entry: dict[str, Any],
    transport: str,
    target_kind: str,
    task_id: str,
    func_name: str,
) -> tuple[_HybridNetwork, LocalNetwork, list[int]]:
    fallback = LocalNetwork()
    _make_task(fallback, task_id, func_name, [], tags={})
    if transport == "nats":
        target, _ = _nats_transport(entry)
    else:
        target, _ = _http_transport(entry, fallback)
    calls: list[int] = []
    network = _HybridNetwork(target_kind, target, fallback)
    return network, fallback, calls


async def _acquire_probe(entry: dict[str, Any], transport: str) -> Observed:
    observed = await _client_probe(entry, transport)
    network, _fallback, calls = _worker_network(
        entry, transport, "task.acquire", "task", "fn"
    )
    worker = Worker(network, "group", "pid")
    worker.register("fn", lambda ctx: calls.append(1) or "done")
    await _deliver_while_released(worker, network, "task")
    assert calls == []
    assert observed == Observed("server_error", status=404)
    return observed


async def _fulfill_probe(entry: dict[str, Any], transport: str) -> Observed:
    observed = await _client_probe(entry, transport)
    network, fallback, calls = _worker_network(
        entry, transport, "task.fulfill", "task", "fn"
    )
    worker = Worker(network, "group", "pid")
    worker.register("fn", lambda ctx: calls.append(1) or "done")
    await _deliver_while_released(worker, network, "task")
    assert calls == [1]
    assert network.release_calls == 0
    assert fallback._promises["task"]["state"] == "pending"
    assert observed == Observed("server_error", status=409)
    return observed


async def _heartbeat_probe(entry: dict[str, Any], transport: str) -> Observed:
    fallback = LocalNetwork()
    if transport == "nats":
        target, _ = _nats_transport(entry)
    else:
        target, _ = _http_transport(entry, fallback)
    network = _HybridNetwork("task.heartbeat", target, fallback)
    task = asyncio.create_task(
        _heartbeat_loop(network, "pid", "task", 1, ttl_ms=20)
    )
    await asyncio.sleep(0.055)
    task.cancel()
    try:
        await task
    except asyncio.CancelledError:
        pass
    assert "task.heartbeat" in network.sent
    return Observed("ok", follow_up="continues")


async def _corrupt_probe(entry: dict[str, Any], transport: str) -> Observed:
    fallback = LocalNetwork()
    task_id = "corrupt-task"
    _make_task(fallback, task_id, "fn", [], tags={})
    fallback._promises[task_id]["param"] = {"data": "bm90IGpzb24"}
    if transport == "nats":
        target, _ = _nats_transport(entry)
    else:
        target, _ = _http_transport(entry, fallback)
    network = _HybridNetwork("promise.get", target, fallback)
    worker = Worker(network, "group", "pid")
    worker.register("fn", lambda ctx: "unreachable")
    await _deliver_while_released(worker, network, task_id)
    assert fallback._promises[task_id]["state"] == "rejected"
    return Observed("worker_rejected", follow_up="rejects")


_PROBES = {
    "malformed_input_request": _client_probe,
    "malformed_input_envelope": _client_probe,
    "quota_state_payload_limit": _client_probe,
    "unavailable_engine_nats_no_responder": _client_probe,
    "unavailable_engine_http_connect": _client_probe,
    "unavailable_engine_http_503": _client_probe,
    "missing_evidence_promise_get": _client_probe,
    "missing_evidence_task_acquire": _acquire_probe,
    "lease_conflict_task_acquire_version_mismatch": _client_probe,
    "malformed_input_function_version": _client_probe,
    "lease_conflict_fulfill": _fulfill_probe,
    "lease_conflict_suspend": _suspend_probe,
    "lease_conflict_heartbeat": _heartbeat_probe,
    "corrupt_payload_value_decode": _corrupt_probe,
    "unknown_future_error": _client_probe,
    "local_wait_timeout": _client_probe,
    "signal_inbox_full": _signal_probe,
    "signal_send_conflict": _signal_probe,
    "signal_send_expired": _signal_probe,
    "signal_send_workflow_finished": _signal_probe,
    "signal_send_generation_closed": _signal_probe,
    "signal_receipt_missing": _signal_probe,
    "signal_bind_conflict": _signal_probe,
    "signal_bind_generation_closed": _signal_probe,
    "signal_bind_workflow_finished": _signal_probe,
    "cancel_request_not_found": _cancel_probe,
    "cancel_get_not_found": _cancel_probe,
    "cancel_ack_not_found": _cancel_probe,
    "cancel_reconcile_not_found": _cancel_probe,
    "cancel_request_intent_conflict": _cancel_probe,
    "cancel_request_unsupported_reason_version": _cancel_probe,
    "cancel_ack_not_acquired": _cancel_probe,
    "cancel_ack_lease_holder_mismatch": _cancel_probe,
    "cancel_ack_conflict": _cancel_probe,
    "cancel_reconcile_conflict": _cancel_probe,
    "cancel_parent_canceled_promise_create": _cancel_probe,
    "cancel_parent_canceled_task_create": _cancel_probe,
}


_EXPECTATIONS = {
    "malformed_input_request": EntryExpectation(
        Observed("server_error", status=400),
        Observed("server_error", status=400),
    ),
    "malformed_input_envelope": EntryExpectation(
        Observed("server_error", status=400),
        Observed("server_error", status=400),
    ),
    "quota_state_payload_limit": EntryExpectation(
        Observed("server_error", status=400),
        Observed("server_error", status=400),
    ),
    "unavailable_engine_nats_no_responder": EntryExpectation(
        Observed("malformed_reply", follow_up="retries_same_identity", retryable=True),
        None,
    ),
    "unavailable_engine_http_connect": EntryExpectation(
        None,
        Observed("connect_error"),
    ),
    "unavailable_engine_http_503": EntryExpectation(
        None,
        Observed("server_error", status=503),
    ),
    "missing_evidence_promise_get": EntryExpectation(
        Observed("server_error", status=404),
        Observed("server_error", status=404),
    ),
    "missing_evidence_task_acquire": EntryExpectation(
        Observed("server_error", status=404),
        Observed("server_error", status=404),
    ),
    "lease_conflict_task_acquire_version_mismatch": EntryExpectation(
        Observed("server_error", status=409, reason="version_mismatch"),
        Observed("server_error", status=409, reason="version_mismatch"),
    ),
    "malformed_input_function_version": EntryExpectation(
        Observed("server_error", status=400),
        Observed("server_error", status=400),
    ),
    "lease_conflict_fulfill": EntryExpectation(
        Observed("server_error", status=409),
        Observed("server_error", status=409),
    ),
    "lease_conflict_suspend": EntryExpectation(
        Observed("suspend_refused", status=409),
        Observed("suspend_refused", status=409),
    ),
    "lease_conflict_heartbeat": EntryExpectation(
        Observed("ok", follow_up="continues"),
        Observed("ok", follow_up="continues"),
    ),
    "corrupt_payload_value_decode": EntryExpectation(
        Observed("worker_rejected", follow_up="rejects"),
        Observed("worker_rejected", follow_up="rejects"),
    ),
    "unknown_future_error": EntryExpectation(
        Observed("unknown_reply", status=418),
        Observed("unknown_reply", status=400, code="future_code"),
    ),
    "local_wait_timeout": EntryExpectation(
        Observed("timeout"),
        Observed("timeout"),
    ),
    # Signal kinds go through SignalClient. Connect recovers the engine code
    # from the Connect error message and reports the NATS engine status.
    "signal_inbox_full": EntryExpectation(
        Observed("server_error", status=429, code="inbox_full"),
        Observed("server_error", status=429, code="inbox_full"),
    ),
    "signal_send_conflict": EntryExpectation(
        Observed("server_error", status=409, code="conflict"),
        Observed("server_error", status=409, code="conflict"),
    ),
    "signal_send_expired": EntryExpectation(
        Observed("server_error", status=410, code="expired"),
        Observed("server_error", status=410, code="expired"),
    ),
    "signal_send_workflow_finished": EntryExpectation(
        Observed("server_error", status=409, code="workflow_finished"),
        Observed("server_error", status=409, code="workflow_finished"),
    ),
    "signal_send_generation_closed": EntryExpectation(
        Observed("server_error", status=409, code="generation_closed"),
        Observed("server_error", status=409, code="generation_closed"),
    ),
    "signal_receipt_missing": EntryExpectation(
        Observed("server_error", status=404),
        Observed("server_error", status=404),
    ),
    "signal_bind_conflict": EntryExpectation(
        Observed("server_error", status=409, code="conflict"),
        Observed("server_error", status=409, code="conflict"),
    ),
    "signal_bind_generation_closed": EntryExpectation(
        Observed("server_error", status=409, code="generation_closed"),
        Observed("server_error", status=409, code="generation_closed"),
    ),
    "signal_bind_workflow_finished": EntryExpectation(
        Observed("server_error", status=409, code="workflow_finished"),
        Observed("server_error", status=409, code="workflow_finished"),
    ),
    "cancel_request_not_found": EntryExpectation(
        Observed("server_error", status=404, code="not_found"),
        Observed("server_error", status=404, code="not_found"),
    ),
    "cancel_get_not_found": EntryExpectation(
        Observed("server_error", status=404, code="not_found"),
        Observed("server_error", status=404, code="not_found"),
    ),
    "cancel_ack_not_found": EntryExpectation(
        Observed("server_error", status=404, code="not_found"),
        Observed("server_error", status=404, code="not_found"),
    ),
    "cancel_reconcile_not_found": EntryExpectation(
        Observed("server_error", status=404, code="not_found"),
        Observed("server_error", status=404, code="not_found"),
    ),
    "cancel_request_intent_conflict": EntryExpectation(
        Observed("server_error", status=409, code="cancel_id_conflict"),
        Observed("server_error", status=409, code="cancel_id_conflict"),
    ),
    "cancel_request_unsupported_reason_version": EntryExpectation(
        Observed("server_error", status=400, code="unsupported_reason_version"),
        Observed("server_error", status=400, code="unsupported_reason_version"),
    ),
    "cancel_ack_not_acquired": EntryExpectation(
        Observed("server_error", status=409, code="not_acquired"),
        Observed("server_error", status=409, code="not_acquired"),
    ),
    "cancel_ack_lease_holder_mismatch": EntryExpectation(
        Observed("server_error", status=409, code="lease_holder_mismatch"),
        Observed("server_error", status=409, code="lease_holder_mismatch"),
    ),
    "cancel_ack_conflict": EntryExpectation(
        Observed("server_error", status=409, code="ack_conflict"),
        Observed("server_error", status=409, code="ack_conflict"),
    ),
    "cancel_reconcile_conflict": EntryExpectation(
        Observed("server_error", status=409, code="reconcile_conflict"),
        Observed("server_error", status=409, code="reconcile_conflict"),
    ),
    "cancel_parent_canceled_promise_create": EntryExpectation(
        Observed("server_error", status=409, code="parent_canceled"),
        Observed("server_error", status=409, code="parent_canceled"),
    ),
    "cancel_parent_canceled_task_create": EntryExpectation(
        Observed("server_error", status=409, code="parent_canceled"),
        Observed("server_error", status=409, code="parent_canceled"),
    ),
}


_XFAIL = {
    ("lease_conflict_heartbeat", "nats"): (
        "a 200 heartbeat reply is treated as proof of lease renewal"
    ),
    ("lease_conflict_heartbeat", "http"): (
        "a 200 heartbeat reply is treated as proof of lease renewal"
    ),
    ("corrupt_payload_value_decode", "nats"): (
        "corrupt task input is settled as rejected instead of parked for an operator"
    ),
    ("corrupt_payload_value_decode", "http"): (
        "corrupt task input is settled as rejected instead of parked for an operator"
    ),
}


def _params() -> list[Any]:
    params = []
    for entry_id in _EXPECTATIONS:
        for transport in ("nats", "http"):
            marks = []
            reason = _XFAIL.get((entry_id, transport))
            if reason is not None:
                marks.append(pytest.mark.xfail(strict=True, reason=reason))
            params.append(pytest.param(entry_id, transport, marks=marks))
    return params


def test_expectations_cover_the_fixture_exactly() -> None:
    missing = set(_ENTRIES) - set(_EXPECTATIONS)
    extra = set(_EXPECTATIONS) - set(_ENTRIES)
    assert not missing, f"fixture entries without a Python expectation: {sorted(missing)}"
    assert not extra, f"Python expectations for removed fixture entries: {sorted(extra)}"


def test_fixture_has_unique_entry_ids() -> None:
    ids = [entry["id"] for entry in _FIXTURE["entries"]]
    assert len(ids) == len(set(ids))


@pytest.mark.parametrize("entry_id, transport", _params())
async def test_sdk_outcome_matches_the_decision_table(
    entry_id: str,
    transport: str,
) -> None:
    entry = _ENTRIES[entry_id]
    expected = getattr(_EXPECTATIONS[entry_id], transport)
    if expected is None:
        assert entry[transport] is None
        return

    observed = await _PROBES[entry_id](entry, transport)

    assert observed == expected
    assert _decision_matches_fixture(entry, observed)
    assert entry["irreversible_effect_authorized"] is False


@pytest.mark.parametrize("transport", ["nats", "http"])
async def test_version_mismatch_reason_selects_correct_request(transport: str) -> None:
    entry = _ENTRIES["lease_conflict_task_acquire_version_mismatch"]
    observed = await _client_probe(entry, transport)
    assert observed.reason == "version_mismatch"
    assert _decision_for(observed) == "correct_request"
    assert entry["safe_action"] == "correct_request"


@pytest.mark.parametrize("transport", ["nats", "http"])
async def test_task_acquire_409_carries_structured_reason(transport: str) -> None:
    entry = _ENTRIES["lease_conflict_task_acquire_version_mismatch"]
    if transport == "nats":
        network, _ = _nats_transport(entry)
    else:
        network, _ = _http_transport(entry)
    with pytest.raises(ServerError) as caught:
        await network.send(
            _envelope(
                "task.acquire",
                {"id": "p", "version": 1, "pid": "pid", "ttl": 1000},
            )
        )
    assert caught.value.status == 409
    assert isinstance(caught.value.data, dict)
    assert caught.value.data["reason"] == "version_mismatch"


@pytest.mark.parametrize("transport", ["nats", "http"])
async def test_unknown_task_reason_keeps_reconcile(transport: str) -> None:
    base = _ENTRIES["lease_conflict_task_acquire_version_mismatch"]
    entry = {
        **base,
        "nats": {**base["nats"], "data_reason": None},
        "http": {**base["http"], "message_prefix": ""},
    }
    observed = await _client_probe(entry, transport)
    assert observed == Observed("server_error", status=409)
    assert _decision_for(observed) == "reconcile"


@pytest.mark.parametrize("transport", ["nats", "http"])
async def test_task_ownership_conflicts_keep_reconcile(transport: str) -> None:
    for entry_id in ("lease_conflict_fulfill", "lease_conflict_suspend"):
        entry = _ENTRIES[entry_id]
        observed = await _PROBES[entry_id](entry, transport)
        assert entry["safe_action"] == "reconcile"
        assert _decision_for(observed) == "reconcile"

    ambiguous = _ENTRIES["unknown_future_error"]
    assert ambiguous["ambiguous"] is True
    observed = await _client_probe(ambiguous, transport)
    assert _decision_for(observed) == "reconcile"


@pytest.mark.xfail(
    strict=True,
    reason="all engine 4xx replies share the ServerError type",
)
async def test_4xx_replies_have_distinct_types() -> None:

    async def capture(entry_id: str) -> BaseException:
        network, _ = _nats_transport(_ENTRIES[entry_id])
        try:
            await network.send(_envelope("promise.get", {"id": "p"}))
        except Exception as exc:
            return exc
        raise AssertionError("expected an error reply")

    malformed = await capture("malformed_input_request")
    missing = await capture("missing_evidence_promise_get")
    assert isinstance(malformed, ServerError) and malformed.status == 400
    assert isinstance(missing, ServerError) and missing.status == 404
    assert type(malformed) is not type(missing)


@pytest.mark.xfail(
    strict=True,
    reason="a NATS no-responders reply is surfaced as MalformedReplyError",
)
async def test_nats_no_responder_is_an_unavailable_engine_error() -> None:
    network, _ = _nats_transport(_ENTRIES["unavailable_engine_nats_no_responder"])
    with pytest.raises(ServerError) as caught:
        await network.send(_envelope("promise.get", {"id": "p"}))
    assert caught.value.status == 503
    assert caught.value.is_infrastructure


async def test_client_decode_error_is_park_not_retry() -> None:
    entry = _ENTRIES["corrupt_payload_value_decode"]
    network, _ = _nats_transport(entry)
    from durable_nats_sdk.client import Promises

    promise = await Promises(network, JsonCodec()).get("corrupt-nats")
    with pytest.raises(json.JSONDecodeError):
        JsonCodec().decode(promise.param)
    assert _decision_for(Observed("decode_error")) == "park"
    assert is_infrastructure_error(json.JSONDecodeError("bad", "doc", 0)) is False


def test_nats_status_header_matches_the_client_library() -> None:
    import nats.js.api

    from durable_nats_sdk import network as network_module

    assert network_module._NATS_STATUS_HEADER == nats.js.api.Header.STATUS.value
    assert network_module._NATS_NO_RESPONDERS_STATUS == nats.aio.client.NO_RESPONDERS_STATUS
