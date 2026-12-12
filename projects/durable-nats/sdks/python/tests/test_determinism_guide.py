"""Executable examples for the Python determinism guide."""

from __future__ import annotations

import inspect
import textwrap
import uuid

import pytest

from durable_nats_sdk.codec import JsonCodec
from durable_nats_sdk.context import Context
from durable_nats_sdk.errors import NondeterminismError
from durable_nats_sdk.journal import DivergenceKind, args_digest
from durable_nats_sdk.lint import lint_source
from durable_nats_sdk.local_network import LocalNetwork
from tests.test_recorded_helpers import CODEC, _promise_get, _run

pytestmark = pytest.mark.asyncio


def safe_uuid(ctx: Context) -> str:
    request_id = yield ctx.uuid()
    return request_id


def remember(ctx: Context, request_id: str) -> str:
    return request_id


def ambient_uuid(ctx: Context) -> str:
    request_id = str(uuid.uuid4())
    yield ctx.step(remember, request_id)
    return request_id


def ambient_uuid_value() -> str:
    return str(uuid.uuid4())


def ambient_uuid_via_helper(ctx: Context) -> str:
    request_id = ambient_uuid_value()
    yield ctx.step(remember, request_id)
    return request_id


def leaf_effect(ctx: Context, request_id: str) -> str:
    return f"leaf:{request_id}"


def child_workflow(ctx: Context, prefix: str) -> str:
    request_id = yield ctx.uuid()
    return (yield ctx.step(leaf_effect, f"{prefix}:{request_id}"))


def parent_workflow(ctx: Context) -> str:
    return (yield ctx.step(child_workflow, "child"))


async def test_safe_uuid_example_replays_from_the_journal(monkeypatch):
    network = LocalNetwork()
    first = await _run(network, safe_uuid)
    monkeypatch.setattr(
        "durable_nats_sdk.durable.uuid.uuid4",
        lambda: uuid.UUID("22222222-2222-4222-8222-222222222222"),
    )

    assert await _run(network, safe_uuid) == first


async def test_ambient_uuid_example_is_flagged_by_lint():
    source = textwrap.dedent(inspect.getsource(ambient_uuid))

    findings = lint_source(source)

    assert [(finding.call, finding.replacement) for finding in findings] == [
        ("uuid.uuid4", "yield ctx.uuid()")
    ]


async def test_helper_hidden_uuid_is_not_flagged_by_lint():
    source = textwrap.dedent(
        inspect.getsource(ambient_uuid_value) + "\n\n" + inspect.getsource(ambient_uuid_via_helper)
    )

    assert lint_source(source) == []


@pytest.mark.parametrize("workflow", [ambient_uuid, ambient_uuid_via_helper])
async def test_ambient_uuid_argument_is_diagnosed_at_replay(monkeypatch, workflow):
    first_id = uuid.UUID("33333333-3333-4333-8333-333333333333")
    replay_id = uuid.UUID("44444444-4444-4444-8444-444444444444")
    generated = iter([first_id, replay_id])
    monkeypatch.setattr("durable_nats_sdk.durable.uuid.uuid4", lambda: next(generated))
    network = LocalNetwork()

    assert await _run(network, workflow) == str(first_id)
    with pytest.raises(NondeterminismError) as err:
        await _run(network, workflow)

    expected = args_digest(JsonCodec.canonical_bytes({"args": [str(first_id)], "kwargs": {}}))
    found = args_digest(JsonCodec.canonical_bytes({"args": [str(replay_id)], "kwargs": {}}))
    assert err.value.child_id == "root/0"
    assert err.value.kind is DivergenceKind.ARGS
    assert err.value.expected == expected
    assert err.value.found == found
    assert CODEC.decode((await _promise_get(network, "root/0")).value) == str(first_id)


async def test_nested_child_and_leaf_effect_are_replayable(monkeypatch):
    network = LocalNetwork()
    first = await _run(network, parent_workflow)
    monkeypatch.setattr(
        "durable_nats_sdk.durable.uuid.uuid4",
        lambda: uuid.UUID("55555555-5555-4555-8555-555555555555"),
    )

    assert await _run(network, parent_workflow) == first
    assert first.startswith("leaf:child:")
    uuid.UUID(first.removeprefix("leaf:child:"))
    assert (await _promise_get(network, "root/0")).tags["workflow:fn"] == "child_workflow"
    assert (await _promise_get(network, "root/0/0")).tags["workflow:fn"] == "durable-nats:uuid"
    assert (await _promise_get(network, "root/0/1")).tags["workflow:fn"] == "leaf_effect"
