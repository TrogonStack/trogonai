"""Object state, replay identity, client recovery and local version fences."""

from __future__ import annotations

import json
from pathlib import Path
from typing import Any
from unittest.mock import AsyncMock, Mock

import pytest

from durable_nats_sdk import (
    Client,
    DurableObject,
    JsonCodec,
    ObjectCommandConflictError,
    ObjectContentionError,
    ObjectContext,
    ObjectHandle,
)
from durable_nats_sdk.connect_network import _build_http_body, _reconstruct_response
from durable_nats_sdk.errors import PayloadTooLargeError
from durable_nats_sdk.local_network import LocalNetwork
from durable_nats_sdk.network import MalformedReplyError, ServerError
from durable_nats_sdk.objects import _fingerprint
from durable_nats_sdk.wire import (
    Envelope,
    Head,
    ResponseEnvelope,
    ResponseHead,
    VERSION,
)

_VECTORS = json.loads(
    (
        Path(__file__).resolve().parents[3] / "conformance" / "object_fingerprints.json"
    ).read_text()
)


def _deposit(ctx: ObjectContext[dict[str, int]], amount: int) -> int:
    ctx.state["balance"] += amount
    return ctx.state["balance"]


def _account(name: str = "account") -> DurableObject[dict[str, int]]:
    return DurableObject(
        name=name,
        initial_state={"balance": 0},
        handlers={"deposit": _deposit},
        views={"state": lambda ctx: ctx.state},
    )


def _get(command_id: str) -> Envelope:
    return Envelope(
        kind="object.get",
        head=Head(corrId=""),
        data={"name": "account", "key": "alice", "commandId": command_id},
    )


def _reply(kind: str, **data: Any) -> ResponseEnvelope:
    return ResponseEnvelope(
        kind=kind, head=ResponseHead(corrId="", status=200, version=VERSION), data=data
    )


@pytest.mark.parametrize("vector", _VECTORS)
def test_shared_object_fingerprint(vector: dict[str, Any]) -> None:
    inputs = [vector["input"]] if "input" in vector else []
    assert (
        _fingerprint(vector["name"], vector["key"], vector["method"], *inputs)
        == vector["fingerprint"]
    )


async def test_views_are_detached_and_never_create_keys() -> None:
    network = LocalNetwork()
    definition = _account()
    alice = ObjectHandle(network, definition, "alice")
    balance = await alice.view("state")
    balance["balance"] += 10
    assert (await network.send(_get("p1"))).data == {"version": 0}
    assert await alice.call("deposit", 2) == 2
    assert (await ObjectHandle(network, definition, "alice").view("state"))[
        "balance"
    ] == 2
    assert (await ObjectHandle(network, definition, "bob").view("state"))[
        "balance"
    ] == 0
    assert (await ObjectHandle(network, _account("other"), "alice").view("state"))[
        "balance"
    ] == 0
    assert definition.initial_state == {"balance": 0}


async def test_none_is_json_null_and_absent_input_has_a_separate_identity() -> None:
    def reset(ctx: ObjectContext, *args: Any) -> None:
        ctx.state = None

    network = LocalNetwork()
    handle = ObjectHandle(
        network, DurableObject("account", None, {"reset": reset}), "alice"
    )
    assert await handle.call("reset", None, command_id="p1") is None
    raw = (await network.send(_get("p1"))).data
    assert raw["state"] == raw["receipt"]["result"] == {"data": "bnVsbA"}
    assert await handle.call("reset", None, command_id="p1") is None
    with pytest.raises(ObjectCommandConflictError):
        await handle.call("reset", command_id="p1")


async def test_recovery_does_not_repeat_unknown_commits_or_recompute_retained_receipts() -> (
    None
):
    network = LocalNetwork()
    original = network.send
    lose_next_reply = True

    async def lose_commit(env: Envelope) -> ResponseEnvelope:
        nonlocal lose_next_reply
        reply = await original(env)
        if env.kind == "object.commit" and lose_next_reply:
            lose_next_reply = False
            raise TimeoutError("lost reply")
        return reply

    network.send = lose_commit
    handler = Mock(side_effect=_deposit)
    handle = ObjectHandle(
        network, DurableObject("account", {"balance": 0}, {"deposit": handler}), "alice"
    )
    with pytest.raises(TimeoutError):
        await handle.call("deposit", 10, command_id="p1")
    assert handler.call_count == 1
    assert await handle.call("deposit", 7) == 17
    assert await handle.call("deposit", 10, command_id="p1") == 10
    with pytest.raises(ObjectCommandConflictError):
        await handle.call("deposit", 12, command_id="p1")
    assert handler.call_count == 2


async def test_recompute_after_a_race_and_bound_repeated_stale_replies() -> None:
    network = LocalNetwork()
    original = network.send
    attempts = 0

    async def racing_commit(env: Envelope) -> ResponseEnvelope:
        nonlocal attempts
        if env.kind == "object.commit":
            attempts += 1
            if attempts == 1:
                competing = env.model_copy(deep=True)
                competing.data["state"] = (
                    JsonCodec().encode({"balance": 4}).model_dump_wire()
                )
                await original(competing)
        return await original(env)

    network.send = racing_commit
    account = ObjectHandle(network, _account(), "alice")
    assert await account.call("deposit", 3) == 7
    assert attempts == 2
    network.send = AsyncMock(
        side_effect=[
            reply
            for _ in range(8)
            for reply in (
                _reply("object.get", version=0),
                _reply("object.commit", committed=False, duplicate=False, version=1),
            )
        ]
    )
    with pytest.raises(ObjectContentionError):
        await account.call("deposit", 1)
    assert network.send.await_count == 16


@pytest.mark.parametrize("bad", [float("nan"), float("inf"), 2**53, (1,), {1: "bad"}])
async def test_lossy_json_rejected_before_commit(bad: Any) -> None:
    def write(ctx: ObjectContext, new_state: Any) -> None:
        ctx.state = new_state

    handle = Client.local().object(
        DurableObject("test", 0, {"write": write}, {"read": lambda ctx: ctx.state}),
        "one",
    )
    with pytest.raises((TypeError, ValueError)):
        await handle.call("write", bad)
    assert await handle.view("read") == 0


async def test_invalid_methods_protected_clients_and_local_limits_fail_closed() -> None:
    async def async_method(ctx: ObjectContext) -> None:
        ctx.state = 100

    with pytest.raises(TypeError, match="synchronous"):
        DurableObject("a", 0, {"async": async_method})
    method = DurableObject("a", 0, {"async": lambda ctx: async_method(ctx)})
    with pytest.raises(TypeError, match="synchronous"):
        await Client.local().object(method, "key").call("async")
    with pytest.raises(ValueError, match="key"):
        Client.local().object(_account(), "bad\x00key")
    with pytest.raises(ValueError, match="protection"):
        ObjectHandle(LocalNetwork(), _account(), "key", codec=Mock(protected=True))
    async with Client.local(payload_limit=512) as client:
        account = client.object(_account(), "alice")
        await account.call("deposit", 1)
        with pytest.raises(PayloadTooLargeError):
            await account.call("deposit", 7, command_id="id" * 512)
        assert await account.view("state") == {"balance": 1}


@pytest.mark.parametrize(
    "data",
    [
        {},
        {"version": False},
        {"version": "0"},
        {"version": 1},
        {"version": 1, "state": {}},
        {"version": 1, "state": {"data": "MA=="}},
        {"version": 1, "state": {"data": "TmFO"}},
        {"version": 2**53, "state": {"data": "MA"}},
        {"version": 0, "state": {"data": "MA"}},
    ],
)
async def test_malformed_snapshot_is_never_retried(data: dict[str, Any]) -> None:
    network = LocalNetwork()
    network.send = AsyncMock(return_value=_reply("object.get", **data))
    with pytest.raises(MalformedReplyError):
        await ObjectHandle(network, _account(), "alice").call("deposit", 10)
    assert network.send.await_count == 1


async def test_malformed_commit_and_server_refusals_are_not_version_retries() -> None:
    network = LocalNetwork()
    handle = ObjectHandle(network, _account(), "alice")
    for reply, error in (
        (
            _reply("object.commit", committed=False, version=0, duplicate=False),
            MalformedReplyError,
        ),
        (_reply("object.commit", version=1), MalformedReplyError),
        (ServerError(409, "object.commit", "version_exhausted"), ServerError),
        (
            ServerError(409, "object.commit", {"code": "command_conflict"}),
            ObjectCommandConflictError,
        ),
    ):
        network.send = AsyncMock(side_effect=[_reply("object.get", version=0), reply])
        with pytest.raises(error) as caught:
            await handle.call("deposit", 2, command_id="p1")
        assert type(caught.value) is error
        assert network.send.await_count == 2


def test_connect_keeps_explicit_zero_and_normalizes_versions() -> None:
    data = {"name": "n", "key": "k", "state": {"data": "e30"}, "expectedVersion": 0}
    assert _build_http_body("object.commit", data, "o") == {**data, "origin": "o"}
    body = {
        "version": "3",
        "state": {"data": "e30"},
        "receipt": {"version": "1", "fingerprint": "1" * 64},
    }
    response = _reconstruct_response("object.get", "c", body, {})
    assert response.data["version"] == 3
    assert response.data["receipt"]["version"] == 1
