"""Journal loads read consecutive ``<parent>/<seq>`` children in bounded pages."""

from __future__ import annotations

import json
from typing import Any

import httpx
import pytest

from durable_nats_sdk.connect_network import ConnectNetwork
from durable_nats_sdk.durable import _make_envelope, load_journal
from durable_nats_sdk.local_network import LocalNetwork
from durable_nats_sdk.network import (
    MalformedReplyError,
    NatsNetwork,
    ServerError,
)
from durable_nats_sdk.wire import ResponseEnvelope
from tests.live_harness import _E2E_ENABLED, _SKIP_MSG
from tests.test_error_decisions import _FakeHttpClient, _FakeMsg, _FakeNats


def _promise(promise_id: str) -> dict[str, Any]:
    return {
        "id": promise_id,
        "state": "pending",
        "param": {},
        "value": {},
        "tags": {},
        "timeoutAt": 0,
        "createdAt": 1,
    }


class _Engine(LocalNetwork):
    """Serves ``count`` journal entries with a chosen page size."""

    def __init__(self, count: int, *, page: int = 32, reject_limit: bool = False) -> None:
        super().__init__()
        self.ids = [f"root/{n}" for n in range(count)]
        self.page = page
        self.reject_limit = reject_limit
        self.requests: list[dict[str, Any]] = []

    async def send(self, envelope: Any) -> ResponseEnvelope:
        data = dict(envelope.data)
        self.requests.append(data)
        if self.reject_limit and "journalLimit" in data:
            raise ServerError(400, envelope.kind, "unknown field")
        if data["id"] not in self.ids:
            raise ServerError(404, envelope.kind, "not found")
        start = self.ids.index(data["id"])
        size = min(self.page, data.get("journalLimit", 1))
        first, *tail = [_promise(i) for i in self.ids[start : start + size]]
        body: dict[str, Any] = {"promise": first}
        if tail:
            body["journalTail"] = tail
        return ResponseEnvelope.model_validate(
            {
                "kind": envelope.kind,
                "head": {"corrId": "c", "status": 200, "version": "v"},
                "data": body,
            }
        )


@pytest.mark.parametrize(
    ("page", "starts"),
    [(32, [0, 32, 40]), (7, [0, 7, 14, 21, 28, 35, 40]), (1, list(range(41)))],
    ids=["full", "short", "single"],
)
async def test_only_a_404_ends_the_journal(page: int, starts: list[int]) -> None:
    engine = _Engine(40, page=page)

    journal = await load_journal(engine, "root")

    assert len(journal) == 40
    assert journal.get("root/39") is not None
    assert [r["id"] for r in engine.requests] == [f"root/{n}" for n in starts]
    assert {r["journalLimit"] for r in engine.requests} == {32}


async def test_an_engine_that_rejects_the_limit_is_read_one_child_at_a_time() -> None:
    engine = _Engine(3, reject_limit=True)

    journal = await load_journal(engine, "root")

    assert len(journal) == 3
    assert [("journalLimit" in r, r["id"]) for r in engine.requests] == [
        (True, "root/0"),
        (False, "root/0"),
        (False, "root/1"),
        (False, "root/2"),
        (False, "root/3"),
    ]


_MALFORMED = {
    "tail-not-a-list": {"promise": _promise("root/0"), "journalTail": {}},
    "tail-null": {"promise": _promise("root/0"), "journalTail": None},
    "null-entry": {"promise": _promise("root/0"), "journalTail": [None]},
    "incomplete-entry": {"promise": _promise("root/0"), "journalTail": [{}]},
    "gap": {"promise": _promise("root/0"), "journalTail": [_promise("root/2")]},
    "duplicate": {"promise": _promise("root/0"), "journalTail": [_promise("root/0")]},
    "leading-zero": {"promise": _promise("root/0"), "journalTail": [_promise("root/01")]},
    "other-parent": {"promise": _promise("other/0")},
    "no-promise": {"journalTail": []},
    "over-limit": {
        "promise": _promise("root/0"),
        "journalTail": [_promise(f"root/{n}") for n in range(1, 33)],
    },
}


def _transport(transport: str, body: dict[str, Any]) -> Any:
    if transport == "nats":
        reply = {
            "kind": "promise.get",
            "head": {"corrId": "c", "status": 200, "version": "v"},
            "data": body,
        }
        return NatsNetwork(_FakeNats(_FakeMsg(json.dumps(reply).encode())), "origin")
    client = _FakeHttpClient(httpx.Response(200, json=body))
    return ConnectNetwork(LocalNetwork(), "http://engine.test", client)  # type: ignore[arg-type]


@pytest.mark.parametrize("transport", ["nats", "http"])
@pytest.mark.parametrize("body", _MALFORMED.values(), ids=_MALFORMED.keys())
async def test_a_malformed_page_is_not_a_gap(transport: str, body: dict[str, Any]) -> None:
    with pytest.raises(MalformedReplyError) as caught:
        await load_journal(_transport(transport, body), "root")

    assert not caught.value.retryable


async def test_connect_sends_the_limit_and_keeps_every_tail_entry() -> None:
    child = {"id": "root/1", "state": "resolved", "createdAt": "5", "settlementSeq": "2"}
    client = _FakeHttpClient(
        httpx.Response(200, json={"promise": _promise("root/0"), "journalTail": [child]})
    )
    network = ConnectNetwork(LocalNetwork(), "http://engine.test", client)  # type: ignore[arg-type]

    response = await network.send(
        _make_envelope("promise.get", {"id": "root/0", "journalLimit": 32})
    )

    assert client.posts[0][1]["journalLimit"] == 32
    assert [p["id"] for p in response.data["journalTail"]] == ["root/1"]
    assert response.data["journalTail"][0]["param"] == {}
    assert response.data["journalTail"][0]["settlementSeq"] == 2


async def _create(network: Any, promise_id: str, size: int = 0) -> None:
    await network.send(
        _make_envelope(
            "promise.create",
            {
                "id": promise_id,
                "timeoutAt": 2**53,
                "param": {"data": "a" * size} if size else {},
                "tags": {},
            },
        )
    )


async def test_local_backend_bounds_the_page_by_count_gap_and_bytes() -> None:
    network = LocalNetwork()
    for n in range(40):
        await _create(network, f"root/{n}")
    for n in (0, 1, 3):
        await _create(network, f"gap/{n}")
    for n in range(3):
        await _create(network, f"big/{n}", 100 * 1024)

    async def tail(promise_id: str) -> list[str]:
        resp = await network.send(
            _make_envelope("promise.get", {"id": promise_id, "journalLimit": 32})
        )
        return [p["id"] for p in resp.data.get("journalTail", [])]

    assert await tail("root/0") == [f"root/{n}" for n in range(1, 32)]
    assert await tail("gap/0") == ["gap/1"]
    assert await tail("big/0") == []
    assert len(await load_journal(network, "root")) == 40
    assert len(await load_journal(network, "big")) == 3


async def test_local_backend_keeps_ordinary_reads_safe_for_long_ids() -> None:
    network = LocalNetwork()
    promise_id = "root/" + "1" * 4_301
    await _create(network, promise_id)

    response = await network.send(_make_envelope("promise.get", {"id": promise_id}))

    assert response.data["promise"]["id"] == promise_id
    assert "journalTail" not in response.data


@pytest.mark.skipif(not _E2E_ENABLED, reason=_SKIP_MSG)
@pytest.mark.parametrize("transport", ["nats", "http"])
async def test_engine_pages_the_journal(live_engine: Any, transport: str) -> None:
    nats = await NatsNetwork.connect(live_engine.nats_url, "journal-batch")
    network: Any = (
        nats
        if transport == "nats"
        else ConnectNetwork(nats, live_engine.http_url, httpx.AsyncClient())
    )
    sent: list[str] = []
    send = network.send

    async def recording(envelope: Any) -> Any:
        if envelope.kind == "promise.get":
            sent.append(envelope.data["id"])
        return await send(envelope)

    try:
        for n in range(40):
            await _create(network, f"root/{n}")
        network.send = recording

        journal = await load_journal(network, "root")

        assert len(journal) == 40
        assert sent == ["root/0", "root/32", "root/40"]
    finally:
        await network.close()
