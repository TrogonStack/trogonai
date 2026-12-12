from __future__ import annotations

from typing import Any

import pytest

from durable_nats_sdk.codec import JsonCodec
from durable_nats_sdk.connect_network import ConnectNetwork
from durable_nats_sdk.context import Context
from durable_nats_sdk.durable import _make_envelope, _promise_create
from durable_nats_sdk.network import LazyNatsNetwork
from durable_nats_sdk.replay import replay_pending
from tests.live_harness import _E2E_ENABLED, _SKIP_MSG, live_engine

pytestmark = pytest.mark.asyncio

CODEC = JsonCodec()


def a(ctx: Context, x: int = 0) -> int:
    return x + 1


def quiet(ctx: Context):
    return "done"
    yield


def effectful(ctx: Context):
    yield ctx.step(a, 1)
    return "done"


async def _search(network: ConnectNetwork, **data: Any) -> dict[str, Any]:
    resp = await network.send(_make_envelope("promise.search", data))
    return resp.data


def _ids(page: dict[str, Any]) -> list[str]:
    return [p["id"] for p in page.get("promises", [])]


@pytest.mark.skipif(not _E2E_ENABLED, reason=_SKIP_MSG)
async def test_search_filters_pages_and_replays_pending(live_engine):
    network = ConnectNetwork.wrap(
        LazyNatsNetwork(live_engine.nats_url, origin="live-search"),
        live_engine.http_url,
    )

    for root_id, fn, tenant in [
        ("run-0", "wf", "x"),
        ("run-1", "wf", "y"),
        ("run-2", "wf", "x"),
        ("run-3", "wf", "y"),
        ("run-4", "wf", "x"),
        ("quiet-0", "quiet", "x"),
    ]:
        await _promise_create(
            network,
            CODEC,
            root_id,
            {"func": fn, "args": [], "kwargs": {}},
            tags={"workflow:fn": fn, "tenant": tenant},
            never_expires=True,
        )
    await _promise_create(
        network, CODEC, "run-0/0", None, tags={"workflow:fn": "wf", "tenant": "x"}, never_expires=True
    )
    await network.send(
        _make_envelope(
            "promise.settle",
            {"id": "run-4", "state": "resolved", "value": CODEC.encode("done").model_dump(exclude_none=True)},
        )
    )

    pending = await _search(network, state="pending", tags={"workflow:fn": "wf"})
    assert _ids(pending) == ["run-0", "run-0/0", "run-1", "run-2", "run-3"]
    assert not pending.get("cursor")

    resolved = await _search(network, state="resolved")
    assert _ids(resolved) == ["run-4"]

    by_tag = await _search(network, state="pending", tags={"workflow:fn": "wf", "tenant": "y"})
    assert _ids(by_tag) == ["run-1", "run-3"]

    seen: list[str] = []
    cursor: str | None = None
    pages = 0
    while True:
        data: dict[str, Any] = {"state": "pending", "tags": {"workflow:fn": "wf"}, "limit": 2}
        if cursor:
            data["cursor"] = cursor
        page = await _search(network, **data)
        assert len(page["promises"]) <= 2
        seen.extend(_ids(page))
        pages += 1
        cursor = page.get("cursor")
        if not cursor:
            break
    assert seen == ["run-0", "run-0/0", "run-1", "run-2", "run-3"]
    assert pages == 3

    with_child = await replay_pending(network, {"wf": quiet, "quiet": quiet}, "wf", page_size=2)
    assert [r.root_id for r in with_child.reports] == ["run-0", "run-1", "run-2", "run-3"]
    assert with_child.counts == {"Diverged": 1, "Completed": 3}
    assert not with_child.safe_to_deploy

    quiet_run = await replay_pending(network, {"wf": quiet, "quiet": quiet}, "quiet")
    assert quiet_run.counts == {"Completed": 1}
    assert quiet_run.safe_to_deploy

    adding = await replay_pending(network, {"wf": effectful, "a": a}, "wf")
    assert adding.counts.get("NewEffect") == 3
    assert not adding.safe_to_deploy
