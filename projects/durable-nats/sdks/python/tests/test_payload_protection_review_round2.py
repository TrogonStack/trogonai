"""Regression tests for the second payload-protection review round."""

from __future__ import annotations

import json
import struct
import time
from typing import Any

import pytest

from durable_nats_sdk.client import Client
from durable_nats_sdk.codec import ProtectedCodec
from durable_nats_sdk.connect_network import ConnectNetwork
from durable_nats_sdk.durable import (
    CoroutineEngine,
    _promise_create,
    _promise_get,
    _settle_promise,
)
from durable_nats_sdk.effects import LfiEffect, RaceEffect, SleepEffect
from durable_nats_sdk.errors import (
    ProtectionError,
    RaceRejectedError,
    UnsupportedEnvelope,
)
from durable_nats_sdk.journal import PARENT_TAG, TIMER_TAG
from durable_nats_sdk.local_network import LocalNetwork
from durable_nats_sdk.network import NatsNetwork
from durable_nats_sdk.protection import (
    ERROR_HEADER,
    KeyEntry,
    PayloadProtection,
    canonical_encode,
)
from durable_nats_sdk.replay import replay
from durable_nats_sdk.report import (
    Completed,
    Failed,
    OutcomeState,
    PendingReplaySummary,
    ReplayReport,
)
from durable_nats_sdk.wire import DurablePromise, Value

ORIGIN = "orders"


def _key(value: int) -> bytes:
    return bytes([value]) * 32


def _config(
    *,
    current: str = "k2",
    keys: dict[str, KeyEntry] | None = None,
    failure_stacks: bool = False,
) -> PayloadProtection:
    entries = keys or {
        "k1": KeyEntry(_key(1), _key(2), read_only=True),
        "k2": KeyEntry(_key(3), _key(4), read_only=False),
    }
    return PayloadProtection(
        {ORIGIN: {"current": current, "keys": entries}},
        failure_stacks=failure_stacks,
    )


def _codec(config: PayloadProtection | None = None) -> ProtectedCodec:
    return ProtectedCodec(ORIGIN, config or _config())


def _promise(
    promise_id: str,
    state: str,
    value: Value,
    *,
    settlement_seq: int | None = None,
) -> DurablePromise:
    now = int(time.time() * 1000)
    return DurablePromise(
        id=promise_id,
        state=state,
        param=Value(),
        value=value,
        tags={},
        timeout_at=now + 3_600_000,
        created_at=now,
        settlement_seq=settlement_seq,
    )


class _UnstringifiableError(Exception):
    def __str__(self) -> str:
        raise RuntimeError("stringify-secret")


@pytest.mark.asyncio
async def test_protected_create_without_param_seals_null() -> None:
    async with Client.local(group=ORIGIN, payload_protection=_config()) as client:
        await client.promises.create("run")
        stored = await client.promises.get("run")

        assert stored.param.data is not None
        assert (
            client._codec.decode(stored.param, promise_id="run", field="param") is None
        )

    async with Client.local(group=ORIGIN) as client:
        await client.promises.create("run")
        stored = await client.promises.get("run")
        assert stored.param.data is None


def test_client_rejects_mismatched_known_transport_origin() -> None:
    network = object.__new__(NatsNetwork)
    network._origin = "transport"

    with pytest.raises(ValueError, match="transport origin"):
        Client(network, ORIGIN, "pid", payload_protection=_config())

    network._origin = ORIGIN
    client = Client(network, ORIGIN, "pid", payload_protection=_config())
    assert client._origin == ORIGIN

    network._origin = "transport"
    Client(network, ORIGIN, "pid")


def test_recursive_values_are_invalid_plaintext() -> None:
    codec = _codec()
    cyclic: list[Any] = []
    cyclic.append(cyclic)

    with pytest.raises(UnsupportedEnvelope) as caught:
        codec.encode(
            cyclic,
            promise_id="run",
            field="value",
            outcome="resolved",
        )
    assert caught.value.reason == "invalid_plaintext"

    with pytest.raises(UnsupportedEnvelope) as caught:
        codec.fingerprint({"cycle": cyclic})
    assert caught.value.reason == "invalid_plaintext"

    assert codec.decode(
        codec.encode([1, [2]], promise_id="run", field="value"),
        promise_id="run",
        field="value",
    ) == [1, [2]]


def test_rejected_failure_shape_is_validated_on_write_and_read() -> None:
    codec = _codec()

    with pytest.raises(UnsupportedEnvelope) as caught:
        codec.encode(
            "scalar",
            promise_id="run",
            field="value",
            headers={ERROR_HEADER: "application"},
            outcome="rejected",
        )
    assert caught.value.reason == "invalid_plaintext"

    malformed = codec.seal_bytes(
        canonical_encode({"name": "Broken", "message": 7}),
        promise_id="run",
        field="value",
        nonce=bytes(12),
        extra_headers={ERROR_HEADER: "application"},
    )
    with pytest.raises(UnsupportedEnvelope) as caught:
        codec.decode(
            malformed.value,
            promise_id="run",
            field="value",
            outcome="rejected",
        )
    assert caught.value.reason == "invalid_plaintext"

    assert (
        codec.decode(
            codec.encode("scalar", promise_id="run", field="value"),
            promise_id="run",
            field="value",
            outcome="resolved",
        )
        == "scalar"
    )


def test_deep_authenticated_value_is_invalid_plaintext() -> None:
    codec = _codec()
    depth = 2000
    raw = b"".join([b"\x05" + struct.pack(">I", 1)] * depth + [b"\x00"])
    sealed = codec.seal_bytes(
        raw,
        promise_id="run",
        field="value",
        nonce=bytes(12),
    )

    with pytest.raises(UnsupportedEnvelope) as caught:
        codec.decode(
            sealed.value,
            promise_id="run",
            field="value",
            outcome="resolved",
        )
    assert caught.value.reason == "invalid_plaintext"


@pytest.mark.asyncio
async def test_failure_normalization_errors_are_typed() -> None:
    async with Client.local(group=ORIGIN, payload_protection=_config()) as client:
        await client.promises.create("run")
        with pytest.raises(UnsupportedEnvelope) as caught:
            await client.promises.reject("run", _UnstringifiableError())

        assert caught.value.reason == "invalid_plaintext"
        assert "stringify-secret" not in str(caught.value)


@pytest.mark.asyncio
async def test_inline_child_failure_normalization_error_is_typed() -> None:
    async with Client.local(group=ORIGIN, payload_protection=_config()) as client:

        def child(ctx: Any) -> None:
            raise _UnstringifiableError()

        def workflow(ctx: Any) -> Any:
            try:
                yield ctx.step(child)
            except Exception as exc:  # noqa: BLE001
                return exc
            return None

        engine = CoroutineEngine(
            client._network,
            client._codec,
            {"child": child, "workflow": workflow},
            "run",
            "pid",
        )
        with pytest.raises(UnsupportedEnvelope) as caught:
            await engine.run(workflow, (), {})

        assert caught.value.reason == "invalid_plaintext"


@pytest.mark.asyncio
async def test_protected_inline_child_live_result_matches_replay() -> None:
    async with Client.local(group=ORIGIN, payload_protection=_config()) as client:

        def child(ctx: Any) -> float:
            return 2.0

        def workflow(ctx: Any) -> Any:
            return (yield ctx.step(child))

        registry = {"child": child, "workflow": workflow}
        live = await CoroutineEngine(
            client._network, client._codec, registry, "run", "pid"
        ).run(workflow, (), {})
        replayed = await CoroutineEngine(
            client._network, client._codec, registry, "run", "pid"
        ).run(workflow, (), {})

        assert isinstance(live, int)
        assert live == 2
        assert isinstance(replayed, int)
        assert replayed == 2


@pytest.mark.parametrize("state", ["rejected_timedout", "rejected_canceled"])
def test_child_lifecycle_marker_is_not_decrypted(state: str) -> None:
    engine = CoroutineEngine(LocalNetwork(), _codec(), {}, "run", "pid")
    promise = _promise("run/0", state, Value())

    with pytest.raises(ValueError) as caught:
        engine._settled_value(promise)

    assert str(caught.value) == "child promise rejected: None"
    assert not isinstance(caught.value, ProtectionError)


@pytest.mark.parametrize("state", ["rejected_timedout", "rejected_canceled"])
def test_winning_lifecycle_race_branch_keeps_rejection(state: str) -> None:
    engine = CoroutineEngine(LocalNetwork(), _codec(), {}, "run", "pid")
    promise = _promise("run/0", state, Value(), settlement_seq=1)

    with pytest.raises(RaceRejectedError) as caught:
        engine._race_branch_value(promise, 0)

    assert caught.value.reason is None
    assert caught.value.state == state


def test_offline_replay_records_lifecycle_marker_without_decoding() -> None:
    engine = CoroutineEngine(LocalNetwork(), _codec(), {}, "run", "pid")
    promise = _promise("run/0", "rejected_timedout", Value())

    outcome = engine._stored_outcome(promise)

    assert outcome.state is OutcomeState.REJECTED
    assert outcome.value is None


def test_race_rejection_message_uses_protected_summary() -> None:
    codec = _codec(_config(failure_stacks=True))
    try:
        raise RuntimeError("race-secret")
    except RuntimeError as exc:
        failure = exc
    value = codec.encode_failure(failure, promise_id="run/0", field="value")
    promise = _promise("run/0", "rejected", value, settlement_seq=3)
    engine = CoroutineEngine(LocalNetwork(), codec, {}, "run", "pid")

    with pytest.raises(RaceRejectedError) as caught:
        engine._race_branch_value(promise, 0)

    message = str(caught.value)
    assert "RuntimeError" in message
    assert "race-secret" in message
    assert "Traceback" not in message
    assert "stack" not in message
    assert caught.value.reason["name"] == "RuntimeError"
    assert "stack" in caught.value.reason


@pytest.mark.asyncio
async def test_rejected_sleep_is_not_treated_as_success() -> None:
    async with Client.local(group=ORIGIN, payload_protection=_config()) as client:
        codec = client._codec
        await _promise_create(
            client._network,
            codec,
            "run/0",
            {"sleep": 0.01},
            tags={TIMER_TAG: "true", PARENT_TAG: "run"},
            timeout_ms=1000,
        )
        await _settle_promise(
            client._network,
            codec,
            "run/0",
            "rejected",
            RuntimeError("timer-rejected"),
        )
        stored = await _promise_get(client._network, "run/0")
        assert stored is not None
        engine = CoroutineEngine(client._network, codec, {}, "run", "pid")

        with pytest.raises(ValueError) as caught:
            await engine._dispatch_sleep(
                SleepEffect("run/0", 0.01), stored, _timer_identity()
            )

        assert "timer-rejected" in str(caught.value)


def _timer_identity() -> Any:
    from durable_nats_sdk.journal import CallIdentity

    return CallIdentity.timer()


def test_rejected_sleep_race_branch_is_not_treated_as_success() -> None:
    codec = _codec()
    value = codec.encode_failure(
        RuntimeError("sleep-race"), promise_id="run/0", field="value"
    )
    promise = _promise("run/0", "rejected", value, settlement_seq=1)
    effect = RaceEffect(
        choice_id="run/choice",
        branches=(SleepEffect("run/0", 1.0), LfiEffect("run/1", "other")),
    )
    engine = CoroutineEngine(LocalNetwork(), codec, {}, "run", "pid")

    with pytest.raises(RaceRejectedError) as caught:
        engine._race_outcome(effect, 0, promise)

    assert "sleep-race" in str(caught.value)


class _GetCountingNetwork(LocalNetwork):
    def __init__(self) -> None:
        super().__init__()
        self.get_calls = 0

    async def send(self, envelope: Any) -> Any:
        if envelope.kind == "promise.get":
            self.get_calls += 1
        return await super().send(envelope)


@pytest.mark.asyncio
async def test_poll_uses_the_record_already_fetched() -> None:
    network = _GetCountingNetwork()
    codec = _codec()
    await _promise_create(network, codec, "run", {"func": "workflow"}, tags={})
    await _settle_promise(network, codec, "run", "resolved", {"ok": True})
    network.get_calls = 0
    engine = CoroutineEngine(network, codec, {}, "run", "pid")

    settled = await engine._wait_for_settlement("run")
    assert settled.id == "run"
    assert network.get_calls == 1

    network.get_calls = 0
    assert await engine._poll_until_settled("run") == {"ok": True}
    assert network.get_calls == 1


def test_validated_protection_mappings_are_read_only() -> None:
    entries = {"k2": KeyEntry(_key(3), _key(4), read_only=False)}
    config = PayloadProtection({ORIGIN: {"current": "k2", "keys": entries}})

    with pytest.raises(TypeError):
        config.origins[ORIGIN] = config.origins[ORIGIN]
    with pytest.raises(TypeError):
        config.origins[ORIGIN].keys["k2"] = KeyEntry(_key(5), _key(6), read_only=False)

    entries["k2"] = KeyEntry(_key(7), _key(8), read_only=False)
    assert config.origins[ORIGIN].keys["k2"].encryption_key == _key(3)


@pytest.mark.parametrize("state", ["rejected_timedout", "rejected_canceled"])
@pytest.mark.asyncio
async def test_replay_root_lifecycle_marker_reports_replayed_exception(
    state: str,
) -> None:
    config = _config()
    async with Client.local(group=ORIGIN, payload_protection=config) as client:
        await client.promises.create(
            "run",
            param={"func": "workflow", "args": [], "kwargs": {}},
        )
        client._network._promises["run"]["state"] = state
        client._network._promises["run"]["value"] = {}

        def workflow(ctx: Any) -> None:
            raise RuntimeError("replayed-boom")

        report = await replay(
            client._network,
            {"workflow": workflow},
            "run",
            payload_protection=config,
            origin=ORIGIN,
        )

        assert isinstance(report.outcome, Failed)
        assert report.outcome.error == "replayed-boom"
        assert report.outcome.matches_stored is None


@pytest.mark.parametrize(
    ("stored_value", "returned", "expected"),
    [(True, 1, False), (1, 1.0, True), (1.0, 1, True)],
)
@pytest.mark.asyncio
async def test_replay_protected_result_uses_canonical_equality(
    stored_value: Any, returned: Any, expected: bool
) -> None:
    config = _config()
    async with Client.local(group=ORIGIN, payload_protection=config) as client:
        await client.promises.create(
            "run",
            param={"func": "workflow", "args": [], "kwargs": {}},
        )
        await _settle_promise(
            client._network, client._codec, "run", "resolved", stored_value
        )

        def workflow(ctx: Any) -> Any:
            return returned

        report = await replay(
            client._network,
            {"workflow": workflow},
            "run",
            payload_protection=config,
            origin=ORIGIN,
        )

        assert isinstance(report.outcome, Completed)
        assert report.outcome.matches_stored is expected


@pytest.mark.asyncio
async def test_protected_replay_reports_redact_repr_and_export() -> None:
    config = _config(failure_stacks=True)
    async with Client.local(group=ORIGIN, payload_protection=config) as client:

        def child(ctx: Any) -> None:
            raise RuntimeError("child-secret")

        def workflow(ctx: Any) -> Any:
            try:
                yield ctx.step(child)
            except (RuntimeError, ValueError):
                pass
            return "root-secret"

        await client.promises.create(
            "run",
            param={"func": "workflow", "args": [], "kwargs": {}},
        )
        result = await CoroutineEngine(
            client._network,
            client._codec,
            {"child": child, "workflow": workflow},
            "run",
            "pid",
        ).run(workflow, (), {})
        await _settle_promise(client._network, client._codec, "run", "resolved", result)

        report = await replay(
            client._network,
            {"child": child, "workflow": workflow},
            "run",
            payload_protection=config,
            origin=ORIGIN,
        )
        summary = PendingReplaySummary(
            function="workflow",
            reports=(report,),
            counts={"Completed": 1},
            protected=True,
        )

        for rendered in (repr(report), str(report), repr(summary), str(summary)):
            assert "root-secret" not in rendered
            assert "child-secret" not in rendered
            assert "Traceback" not in rendered
            assert "redacted" in rendered

        exported = json.dumps(report.to_dict())
        summary_exported = json.dumps(summary.to_dict())
        for rendered in (exported, summary_exported):
            assert "root-secret" not in rendered
            assert "child-secret" not in rendered
            assert "Traceback" not in rendered
            assert "redacted" in rendered

        assert isinstance(report.outcome, Completed)
        assert report.outcome.value == "root-secret"


def test_clear_replay_report_rendering_is_unchanged() -> None:
    report = ReplayReport(
        root_id="run",
        calls=(),
        outcome=Completed("visible"),
    )

    assert "visible" in repr(report)
    assert report.to_dict()["outcome"]["value"] == "visible"


def test_client_rejects_mismatched_origin_behind_transport_wrapper() -> None:
    inner = object.__new__(NatsNetwork)
    inner._origin = "transport"
    wrapper = object.__new__(ConnectNetwork)
    wrapper._inner = inner

    with pytest.raises(ValueError, match="transport origin"):
        Client(wrapper, ORIGIN, "pid", payload_protection=_config())

    inner._origin = ORIGIN
    assert Client(wrapper, ORIGIN, "pid", payload_protection=_config())._origin == ORIGIN


def test_public_failure_object_normalization_error_is_typed() -> None:
    with pytest.raises(UnsupportedEnvelope) as caught:
        _codec().failure_object(_UnstringifiableError())

    assert caught.value.reason == "invalid_plaintext"
    assert "stringify-secret" not in str(caught.value)


def test_protected_failed_report_export_redacts_error() -> None:
    report = ReplayReport(
        root_id="run",
        calls=(),
        outcome=Failed("failure-secret", matches_stored=True),
        protected=True,
    )

    for rendered in (repr(report), json.dumps(report.to_dict())):
        assert "failure-secret" not in rendered
        assert "redacted" in rendered
    assert report.to_dict()["outcome"]["matches_stored"] is True


def test_protected_summary_redacts_unprotected_inner_reports() -> None:
    inner = ReplayReport(root_id="run", calls=(), outcome=Completed("inner-secret"))
    summary = PendingReplaySummary(
        function="workflow",
        reports=(inner,),
        counts={"Completed": 1},
        protected=True,
    )

    for rendered in (repr(summary), str(summary), json.dumps(summary.to_dict())):
        assert "inner-secret" not in rendered
        assert "redacted" in rendered
    assert "inner-secret" in repr(inner)
