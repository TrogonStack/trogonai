"""Unit tests for ConnectNetwork translation logic.

Tests cover:
- kind -> endpoint + HTTP body mapping
- response envelope reconstruction for every kind
- error code -> status mapping
- proto3 JSON default-filling (task version, resumes, preload)
- Value normalization (empty data/headers stripped)
"""

from __future__ import annotations

import json
import asyncio
from typing import Any
from unittest.mock import AsyncMock, MagicMock

import httpx
import pytest

from durable_nats_sdk.connect_network import (
    _CONNECT_ERROR_CODE_TO_STATUS,
    _KIND_TO_ENDPOINT,
    _build_http_body,
    _normalize_value,
    _reconstruct_response,
)
from durable_nats_sdk.wire import VERSION


# ---------------------------------------------------------------------------
# _normalize_value
# ---------------------------------------------------------------------------

def test_normalize_value_empty_data_removed():
    assert _normalize_value({"data": ""}) is None


def test_normalize_value_empty_headers_removed():
    assert _normalize_value({"headers": {}}) is None


def test_normalize_value_non_empty_data_kept():
    assert _normalize_value({"data": "abc"}) == {"data": "abc"}


def test_normalize_value_non_empty_headers_kept():
    assert _normalize_value({"headers": {"k": "v"}}) == {"headers": {"k": "v"}}


def test_normalize_value_passthrough_non_dict():
    assert _normalize_value("hello") == "hello"
    assert _normalize_value(None) is None
    assert _normalize_value(42) == 42


# ---------------------------------------------------------------------------
# _build_http_body
# ---------------------------------------------------------------------------

def test_build_body_promise_get():
    body = _build_http_body("promise.get", {"id": "p1"}, "orig")
    assert body == {"origin": "orig", "id": "p1"}


def test_build_body_promise_create():
    body = _build_http_body(
        "promise.create",
        {"id": "p1", "timeoutAt": 9999, "param": {"data": "x"}, "tags": {"k": "v"}},
        "orig",
    )
    assert body["id"] == "p1"
    assert body["timeoutAt"] == 9999
    assert body["param"] == {"data": "x"}
    assert body["tags"] == {"k": "v"}
    assert body["origin"] == "orig"


def test_build_body_promise_settle():
    body = _build_http_body(
        "promise.settle",
        {"id": "p1", "state": "resolved", "value": {"data": "42"}},
        "orig",
    )
    assert body["state"] == "resolved"
    assert body["value"] == {"data": "42"}


def test_build_body_promise_register_callback():
    body = _build_http_body(
        "promise.register_callback",
        {"awaiter": "t1", "awaited": "p1"},
        "orig",
    )
    assert body["awaiter"] == "t1"
    assert body["awaited"] == "p1"


def test_build_body_task_create_nested_action():
    data = {
        "pid": "worker1",
        "ttl": 5000,
        "action": {
            "data": {
                "id": "p2",
                "timeoutAt": 1000,
                "param": {"data": "hi"},
                "tags": {"a": "b"},
            }
        },
    }
    body = _build_http_body("task.create", data, "orig")
    assert body["pid"] == "worker1"
    assert body["ttl"] == 5000
    assert body["action"]["promiseId"] == "p2"
    assert body["action"]["promiseTimeoutAt"] == 1000
    assert body["action"]["promiseParam"] == {"data": "hi"}
    assert body["action"]["promiseTags"] == {"a": "b"}


def test_build_body_task_acquire():
    body = _build_http_body(
        "task.acquire",
        {"id": "t1", "version": 3, "pid": "w1", "ttl": 10000},
        "orig",
    )
    assert body == {"origin": "orig", "id": "t1", "version": 3, "pid": "w1", "ttl": 10000}


def test_build_body_task_acquire_omits_an_empty_declaration():
    body = _build_http_body(
        "task.acquire",
        {
            "id": "t1",
            "version": 3,
            "pid": "w1",
            "ttl": 10000,
            "declaration": [],
        },
        "orig",
    )
    assert body == {"origin": "orig", "id": "t1", "version": 3, "pid": "w1", "ttl": 10000}


def test_worker_announce_endpoint():
    assert _KIND_TO_ENDPOINT["worker.announce"] == ("WorkerService", "Announce")


@pytest.mark.parametrize(
    ("kind", "method"),
    [
        ("object.invoke", "InvokeObject"),
        ("object.get", "GetObject"),
        ("object.commit", "CommitObject"),
        ("object.turn", "TurnObject"),
        ("object.turn.commit", "CommitObjectTurn"),
    ],
)
def test_object_endpoint(kind: str, method: str):
    assert _KIND_TO_ENDPOINT[kind] == ("ObjectService", method)


def test_build_body_worker_announce_omits_an_empty_declaration():
    body = _build_http_body(
        "worker.announce",
        {"group": "main", "declaration": []},
        "orig",
    )
    assert body == {"origin": "orig", "group": "main"}


def test_build_body_task_release():
    body = _build_http_body("task.release", {"id": "t1", "version": 2}, "orig")
    assert body == {"origin": "orig", "id": "t1", "version": 2}


def test_build_body_task_heartbeat():
    data = {"pid": "w1", "tasks": [{"id": "t1", "version": 1}, {"id": "t2", "version": 0}]}
    body = _build_http_body("task.heartbeat", data, "orig")
    assert body["pid"] == "w1"
    assert body["tasks"] == [{"id": "t1", "version": 1}, {"id": "t2", "version": 0}]


def test_build_body_task_fulfill():
    data = {
        "id": "t1",
        "version": 4,
        "action": {"data": {"state": "resolved", "value": {"data": "ok"}}},
    }
    body = _build_http_body("task.fulfill", data, "orig")
    assert body["id"] == "t1"
    assert body["version"] == 4
    assert body["action"]["promiseState"] == "resolved"
    assert body["action"]["promiseValue"] == {"data": "ok"}


def test_build_body_task_suspend():
    data = {
        "id": "t1",
        "version": 2,
        "actions": [
            {"data": {"awaiter": "t1", "awaited": "p_child"}},
        ],
    }
    body = _build_http_body("task.suspend", data, "orig")
    assert body["callbacks"] == [{"awaiter": "t1", "awaited": "p_child"}]


def test_build_body_task_fence_promise_create():
    data = {
        "id": "t1",
        "version": 1,
        "action": {
            "kind": "promise.create",
            "data": {"id": "p_child", "timeoutAt": 999, "param": {}, "tags": {}},
        },
    }
    body = _build_http_body("task.fence", data, "orig")
    assert body["action"]["kind"] == "TASK_FENCE_KIND_PROMISE_CREATE"
    assert body["action"]["promiseId"] == "p_child"
    assert body["action"]["promiseTimeoutAt"] == 999


def test_build_body_task_fence_promise_settle():
    data = {
        "id": "t1",
        "version": 1,
        "action": {
            "kind": "promise.settle",
            "data": {"id": "p1", "state": "resolved", "value": {}},
        },
    }
    body = _build_http_body("task.fence", data, "orig")
    assert body["action"]["kind"] == "TASK_FENCE_KIND_PROMISE_SETTLE"
    assert body["action"]["promiseId"] == "p1"
    assert body["action"]["promiseState"] == "resolved"


def test_build_body_task_halt_continue():
    assert _build_http_body("task.halt", {"id": "t1"}, "orig") == {"origin": "orig", "id": "t1"}
    assert _build_http_body("task.continue", {"id": "t1"}, "orig") == {"origin": "orig", "id": "t1"}


def test_build_body_schedule_create():
    data = {
        "id": "s1",
        "cron": "* * * * *",
        "promiseId": "p_sched",
        "promiseTimeout": 86400000,
        "promiseParam": {"data": "x"},
        "promiseTags": {"t": "v"},
    }
    body = _build_http_body("schedule.create", data, "orig")
    assert body["cron"] == "* * * * *"
    assert body["promiseId"] == "p_sched"
    assert body["promiseTags"] == {"t": "v"}


def test_build_body_schedule_get_delete():
    assert _build_http_body("schedule.get", {"id": "s1"}, "orig") == {"origin": "orig", "id": "s1"}
    assert _build_http_body("schedule.delete", {"id": "s1"}, "orig") == {"origin": "orig", "id": "s1"}


# ---------------------------------------------------------------------------
# _reconstruct_response
# ---------------------------------------------------------------------------

_PROMISE = {
    "id": "p1",
    "state": "pending",
    "param": {"data": "hi"},
    "value": {},
    "tags": {},
    "timeoutAt": 1000,
    "createdAt": 500,
}

_TASK = {
    "id": "t1",
    "state": "acquired",
    "version": 3,
    "resumes": [],
}


def test_reconstruct_promise_get():
    resp = _reconstruct_response("promise.get", "cid", {"promise": _PROMISE}, {})
    assert resp.kind == "promise.get"
    assert resp.head.corr_id == "cid"
    assert resp.head.status == 200
    assert resp.data["promise"]["id"] == "p1"


def test_reconstruct_promise_get_defaults_filled():
    minimal = {"id": "p1", "state": "pending", "param": {}, "value": {}, "tags": {}}
    resp = _reconstruct_response("promise.get", "cid", {"promise": minimal}, {})
    assert resp.data["promise"]["timeoutAt"] == 0
    assert resp.data["promise"]["createdAt"] == 0


def test_reconstruct_promise_value_empty_data_normalized():
    raw = dict(_PROMISE)
    raw["value"] = {"data": "", "headers": {}}
    resp = _reconstruct_response("promise.get", "cid", {"promise": raw}, {})
    assert resp.data["promise"]["value"] == {}


def test_reconstruct_promise_register_callback_empty_data():
    resp = _reconstruct_response("promise.register_callback", "cid", {}, {})
    assert resp.data == {}


def test_reconstruct_task_get():
    resp = _reconstruct_response("task.get", "cid", {"task": _TASK}, {})
    assert resp.data["task"]["version"] == 3
    assert resp.data["task"]["resumes"] == []


def test_reconstruct_task_get_defaults():
    minimal = {"id": "t1", "state": "pending"}
    resp = _reconstruct_response("task.get", "cid", {"task": minimal}, {})
    assert resp.data["task"]["version"] == 0
    assert resp.data["task"]["resumes"] == []


def test_reconstruct_task_create_defaults_preload():
    http_body = {"task": _TASK, "promise": _PROMISE}
    resp = _reconstruct_response("task.create", "cid", http_body, {})
    assert resp.data["preload"] == []
    assert resp.data["task"]["id"] == "t1"
    assert resp.data["promise"]["id"] == "p1"


def test_reconstruct_task_acquire_with_preload():
    http_body = {"task": _TASK, "promise": _PROMISE, "preload": ["x"]}
    resp = _reconstruct_response("task.acquire", "cid", http_body, {})
    assert resp.data["preload"] == ["x"]


def test_reconstruct_task_suspend_parked_has_empty_data():
    resp = _reconstruct_response("task.suspend", "cid", {}, {})
    assert resp.data == {}


def test_reconstruct_task_suspend_300_status():
    resp = _reconstruct_response("task.suspend", "cid", {"status": 300, "preload": []}, {})
    assert resp.head.status == 300
    assert resp.data == {"preload": []}


def test_reconstruct_task_fulfill():
    resp = _reconstruct_response("task.fulfill", "cid", {"promise": _PROMISE}, {})
    assert resp.data["promise"]["id"] == "p1"


def test_reconstruct_task_release_empty():
    resp = _reconstruct_response("task.release", "cid", {}, {})
    assert resp.data == {}


def test_reconstruct_task_heartbeat_empty():
    resp = _reconstruct_response("task.heartbeat", "cid", {}, {})
    assert resp.data == {}


def test_reconstruct_task_halt_continue():
    assert _reconstruct_response("task.halt", "cid", {}, {}).data == {}
    assert _reconstruct_response("task.continue", "cid", {}, {}).data == {}


def test_reconstruct_task_fence():
    http_body = {
        "actionPromise": _PROMISE,
        "actionStatus": 201,
        "preload": ["item"],
    }
    req_data = {"action": {"kind": "promise.create"}}
    resp = _reconstruct_response("task.fence", "cid", http_body, req_data)
    assert resp.data["preload"] == ["item"]
    fence_action = resp.data["action"]
    assert fence_action["kind"] == "promise.create"
    assert fence_action["head"]["status"] == 201
    assert fence_action["head"]["corrId"] == "cid"
    assert fence_action["data"]["promise"]["id"] == "p1"


def test_reconstruct_task_fence_no_action_promise():
    req_data = {"action": {"kind": "promise.settle"}}
    resp = _reconstruct_response("task.fence", "cid", {}, req_data)
    assert resp.data["action"]["data"]["promise"] == {}
    assert resp.data["preload"] == []


def test_reconstruct_schedule_get():
    sched = {"id": "s1", "cron": "* * * * *", "promiseId": "p1"}
    resp = _reconstruct_response("schedule.get", "cid", {"schedule": sched}, {})
    assert resp.data["schedule"]["id"] == "s1"


def test_reconstruct_schedule_delete_empty():
    resp = _reconstruct_response("schedule.delete", "cid", {}, {})
    assert resp.data == {}


# ---------------------------------------------------------------------------
# Error code mapping
# ---------------------------------------------------------------------------

def test_error_code_mapping():
    assert _CONNECT_ERROR_CODE_TO_STATUS["invalid_argument"] == 400
    assert _CONNECT_ERROR_CODE_TO_STATUS["not_found"] == 404
    assert _CONNECT_ERROR_CODE_TO_STATUS["already_exists"] == 409
    assert _CONNECT_ERROR_CODE_TO_STATUS["failed_precondition"] == 422
    assert _CONNECT_ERROR_CODE_TO_STATUS["permission_denied"] == 403
    assert _CONNECT_ERROR_CODE_TO_STATUS["unimplemented"] == 501
    assert _CONNECT_ERROR_CODE_TO_STATUS["unavailable"] == 503


# ---------------------------------------------------------------------------
# ConnectNetwork.send integration with mocked httpx
# ---------------------------------------------------------------------------

def _make_mock_response(status_code: int, body: dict[str, Any]) -> httpx.Response:
    return httpx.Response(
        status_code=status_code,
        content=json.dumps(body).encode(),
        headers={"content-type": "application/json"},
    )


@pytest.mark.asyncio
async def test_connect_network_send_routes_known_kind():
    from durable_nats_sdk.connect_network import ConnectNetwork
    from durable_nats_sdk.wire import Envelope, Head

    inner = MagicMock()
    inner._origin = "test-group"

    http_client = MagicMock(spec=httpx.AsyncClient)
    http_client.post = AsyncMock(
        return_value=_make_mock_response(200, {"promise": dict(_PROMISE)})
    )

    net = ConnectNetwork(inner, "http://localhost:9999", http_client)

    env = Envelope(
        kind="promise.get",
        head=Head(corrId="", version=VERSION, **{"workflow:origin": "test-group"}),
        data={"id": "p1"},
    )
    resp = await net.send(env)

    http_client.post.assert_called_once()
    call_args = http_client.post.call_args
    assert "PromiseService/Get" in call_args[0][0]
    assert call_args[1]["json"]["id"] == "p1"
    assert resp.data["promise"]["id"] == "p1"


@pytest.mark.asyncio
async def test_connect_network_delegates_debug_kind():
    from durable_nats_sdk.connect_network import ConnectNetwork
    from durable_nats_sdk.wire import Envelope, Head, ResponseEnvelope, ResponseHead

    inner = MagicMock()
    inner._origin = "test-group"
    inner.send = AsyncMock(
        return_value=ResponseEnvelope(
            kind="debug.echo",
            head=ResponseHead(corrId="cid", status=200, version=VERSION),
            data={"echo": "hi"},
        )
    )

    http_client = MagicMock(spec=httpx.AsyncClient)
    net = ConnectNetwork(inner, "http://localhost:9999", http_client)

    env = Envelope(
        kind="debug.echo",
        head=Head(corrId="", version=VERSION, **{"workflow:origin": "test-group"}),
        data={"msg": "hi"},
    )
    resp = await net.send(env)

    inner.send.assert_called_once_with(env)
    http_client.post.assert_not_called() if hasattr(http_client, "post") else None
    assert resp.data["echo"] == "hi"


@pytest.mark.asyncio
async def test_connect_network_raises_server_error_on_http_4xx():
    from durable_nats_sdk.connect_network import ConnectNetwork
    from durable_nats_sdk.network import ServerError
    from durable_nats_sdk.wire import Envelope, Head

    inner = MagicMock()
    inner._origin = "test-group"

    http_client = MagicMock(spec=httpx.AsyncClient)
    http_client.post = AsyncMock(
        return_value=_make_mock_response(404, {"code": "not_found", "message": "promise not found"})
    )

    net = ConnectNetwork(inner, "http://localhost:9999", http_client)
    env = Envelope(
        kind="promise.get",
        head=Head(corrId="", version=VERSION, **{"workflow:origin": "test-group"}),
        data={"id": "missing"},
    )

    with pytest.raises(ServerError) as exc_info:
        await net.send(env)

    assert exc_info.value.status == 404


@pytest.mark.asyncio
@pytest.mark.parametrize(
    ("details", "expected_status"),
    [
        ([{"type": "durable_nats.v1.GoneErrorDetail", "value": ""}], 410),
        ([{"type": "durable_nats.v1.GoneErrorDetail", "value": "bad"}], 422),
        ([], 422),
    ],
)
async def test_connect_gone_detail_distinguishes_failed_preconditions(details, expected_status):
    from durable_nats_sdk.connect_network import ConnectNetwork
    from durable_nats_sdk.network import ServerError
    from durable_nats_sdk.wire import Envelope, Head

    inner = MagicMock()
    inner._origin = "test-group"
    http_client = MagicMock(spec=httpx.AsyncClient)
    body = {"code": "failed_precondition", "message": "opaque", "details": details}
    http_client.post = AsyncMock(return_value=_make_mock_response(400, body))
    net = ConnectNetwork(inner, "http://localhost:9999", http_client)
    env = Envelope(
        kind="promise.get",
        head=Head(corrId="", version=VERSION, **{"workflow:origin": "test-group"}),
        data={"id": "p1"},
    )

    with pytest.raises(ServerError) as caught:
        await net.send(env)

    assert caught.value.status == expected_status
    assert caught.value.data == "opaque"


@pytest.mark.asyncio
async def test_connect_network_unknown_error_code_maps_to_500():
    from durable_nats_sdk.connect_network import ConnectNetwork
    from durable_nats_sdk.network import ServerError
    from durable_nats_sdk.wire import Envelope, Head

    inner = MagicMock()
    inner._origin = "test-group"

    http_client = MagicMock(spec=httpx.AsyncClient)
    http_client.post = AsyncMock(
        return_value=_make_mock_response(500, {"code": "internal", "message": "oops"})
    )

    net = ConnectNetwork(inner, "http://localhost:9999", http_client)
    env = Envelope(
        kind="promise.get",
        head=Head(corrId="", version=VERSION, **{"workflow:origin": "test-group"}),
        data={"id": "p1"},
    )

    with pytest.raises(ServerError) as exc_info:
        await net.send(env)

    assert exc_info.value.status == 500


@pytest.mark.asyncio
async def test_connect_network_truncated_reply_is_malformed():
    from durable_nats_sdk.connect_network import ConnectNetwork
    from durable_nats_sdk.network import MalformedReplyError
    from durable_nats_sdk.wire import Envelope, Head

    inner = MagicMock()
    inner._origin = "test-group"

    http_client = MagicMock(spec=httpx.AsyncClient)
    http_client.post = AsyncMock(
        return_value=httpx.Response(
            status_code=200, content=b'{"promise": {"id"', headers={"content-type": "application/json"}
        )
    )

    net = ConnectNetwork(inner, "http://localhost:9999", http_client)
    env = Envelope(
        kind="promise.get",
        head=Head(corrId="", version=VERSION, **{"workflow:origin": "test-group"}),
        data={"id": "p1"},
    )

    with pytest.raises(MalformedReplyError):
        await net.send(env)


@pytest.mark.asyncio
async def test_connect_network_request_timeout_covers_stalled_headers():
    from durable_nats_sdk.connect_network import ConnectNetwork
    from durable_nats_sdk.wire import Envelope, Head

    inner = MagicMock()
    inner._origin = "test-group"
    http_client = MagicMock(spec=httpx.AsyncClient)

    async def stalled_post(*_args: Any, **_kwargs: Any) -> httpx.Response:
        await asyncio.sleep(1)
        return _make_mock_response(200, {"promise": dict(_PROMISE)})

    http_client.post = stalled_post
    net = ConnectNetwork(inner, "http://localhost:9999", http_client, request_timeout=0.01)
    env = Envelope(
        kind="promise.get",
        head=Head(corrId="", version=VERSION, **{"workflow:origin": "test-group"}),
        data={"id": "p1"},
    )

    with pytest.raises(TimeoutError, match="Connect request exceeded"):
        await net.send(env)
