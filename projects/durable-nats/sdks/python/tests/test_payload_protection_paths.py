"""End-to-end protected value paths through the Python SDK."""

from __future__ import annotations

import base64
import json
import time
from typing import Any

import pytest

from durable_nats_sdk.client import Client
from durable_nats_sdk.codec import ProtectedCodec
from durable_nats_sdk.errors import (
    AuthenticationFailed,
    KeyNotFound,
    UnsupportedEnvelope,
)
from durable_nats_sdk.local_network import LocalNetwork
from durable_nats_sdk.protection import (
    KeyEntry,
    PayloadProtection,
    make_signal_binding,
    restore_receipt,
)
from durable_nats_sdk.replay import replay
from durable_nats_sdk.report import Completed
from durable_nats_sdk.retry import NeverRetry
from durable_nats_sdk.schedules import Schedules
from durable_nats_sdk.signals import Signals
from durable_nats_sdk.worker import Worker
from durable_nats_sdk.wire import ResponseEnvelope, ResponseHead, Value, VERSION

from tests.test_payload_protection import protection_config

pytestmark = pytest.mark.asyncio

ORIGIN = "orders"
SENTINEL = "PROTECTED-SENTINEL-7f3a9c"


def _key(value: int) -> bytes:
    return bytes([value]) * 32


def _config(
    *,
    current: str = "k2",
    keys: dict[str, KeyEntry] | None = None,
) -> PayloadProtection:
    entries = keys or {
        "k1": KeyEntry(_key(1), _key(2), read_only=True),
        "k2": KeyEntry(_key(3), _key(4), read_only=False),
    }
    return PayloadProtection({ORIGIN: {"current": current, "keys": entries}})


def _codec(config: PayloadProtection | None = None) -> ProtectedCodec:
    return ProtectedCodec(ORIGIN, config or _config())


def _execute(task_id: str, version: int = 0) -> bytes:
    return json.dumps(
        {
            "kind": "execute",
            "head": {"serverUrl": ""},
            "data": {"task": {"id": task_id, "version": version}},
        }
    ).encode()


def _seed_task(
    client: Client,
    task_id: str,
    func: str,
    args: list[Any],
    *,
    tags: dict[str, str] | None = None,
) -> None:
    network = client._network
    codec = client._codec
    param = codec.encode(
        {"func": func, "args": args, "kwargs": {}},
        promise_id=task_id,
        field="param",
    )
    now = int(time.time() * 1000)
    network._promises[task_id] = {
        "id": task_id,
        "state": "pending",
        "param": param.model_dump_wire(),
        "value": {},
        "tags": tags or {"workflow:fn": func},
        "timeoutAt": now + 3_600_000,
        "createdAt": now,
    }
    network._tasks[task_id] = {
        "id": task_id,
        "state": "pending",
        "version": 0,
        "resumes": [],
        "ttl": 30_000,
        "pid": None,
    }


def _assert_sentinel_absent(value: Any) -> None:
    rendered = json.dumps(value)
    encoded = base64.urlsafe_b64encode(SENTINEL.encode()).rstrip(b"=").decode()
    assert SENTINEL not in rendered
    assert encoded not in rendered


async def test_workflow_and_child_values_are_protected() -> None:
    async with Client.local(group=ORIGIN, payload_protection=_config()) as client:
        def child(ctx: Any, value: Any) -> Any:
            return {"echo": value}

        def workflow(ctx: Any, value: Any) -> Any:
            child_result = yield ctx.step(child, value)
            return {"child": child_result, "empty": "", "none": None}

        worker = client.worker()
        worker.register("child", child)
        worker.register("workflow", workflow)
        _seed_task(client, "run", "workflow", [SENTINEL])

        await worker._handle_message(_execute("run"))

        root = await client.promises.get("run")
        child_promise = await client.promises.get("run/0")
        assert root.is_resolved
        assert child_promise.is_resolved
        assert root.param.headers is not None
        assert root.value.headers is not None
        assert child_promise.param.headers is not None
        assert child_promise.value.headers is not None
        assert root.param.headers["durable-nats:key-alias"] == "k2"
        assert root.value.headers["durable-nats:key-alias"] == "k2"
        assert child_promise.tags["workflow:args"].startswith("v1.k2.")
        assert len(child_promise.tags["workflow:args"].split(".")[-1]) == 43
        _assert_sentinel_absent(
            {
                "param": root.param.model_dump(),
                "value": root.value.model_dump(),
                "child_param": child_promise.param.model_dump(),
                "child_value": child_promise.value.model_dump(),
            }
        )

        codec = _codec()
        assert codec.decode(root.param, promise_id="run", field="param") == {
            "func": "workflow",
            "args": [SENTINEL],
            "kwargs": {},
        }
        assert codec.decode(
            root.value, promise_id="run", field="value", outcome="resolved"
        ) == {"child": {"echo": SENTINEL}, "empty": "", "none": None}
        assert codec.decode(
            child_promise.param, promise_id="run/0", field="param"
        ) == {"func": "child", "args": [SENTINEL], "kwargs": {}}
        assert codec.decode(
            child_promise.value,
            promise_id="run/0",
            field="value",
            outcome="resolved",
        ) == {"echo": SENTINEL}


async def test_workflow_and_child_failures_are_protected(
    caplog: pytest.LogCaptureFixture,
) -> None:
    async with Client.local(group=ORIGIN, payload_protection=_config()) as client:
        def child(ctx: Any) -> Any:
            raise RuntimeError(SENTINEL)

        def workflow(ctx: Any) -> Any:
            yield ctx.step(child)

        worker = client.worker()
        worker.register("child", child, retry=NeverRetry())
        worker.register("workflow", workflow)
        _seed_task(client, "run", "workflow", [])

        await worker._handle_message(_execute("run"))

        root = await client.promises.get("run")
        child_promise = await client.promises.get("run/0")
        assert root.is_rejected
        assert child_promise.is_rejected
        assert root.value.headers is not None
        assert child_promise.value.headers is not None
        assert root.value.headers["workflow:error"] == "application"
        assert child_promise.value.headers["workflow:error"] == "application"
        _assert_sentinel_absent(
            {
                "root": root.value.model_dump(),
                "child": child_promise.value.model_dump(),
            }
        )
        assert SENTINEL not in caplog.text

        codec = _codec()
        assert codec.decode(
            root.value, promise_id="run", field="value", outcome="rejected"
        ) == {"name": "RuntimeError", "message": SENTINEL}
        assert codec.decode(
            child_promise.value,
            promise_id="run/0",
            field="value",
            outcome="rejected",
        ) == {"name": "RuntimeError", "message": SENTINEL}


async def test_external_wait_value_is_protected() -> None:
    async with Client.local(group=ORIGIN, payload_protection=_config()) as client:
        await client.waits.resolve("approval", {"token": SENTINEL})
        promise = await client.waits.get("approval")

        assert promise.value.headers is not None
        assert promise.value.headers["durable-nats:key-alias"] == "k2"
        _assert_sentinel_absent(promise.value.model_dump())
        assert _codec().decode(
            promise.value,
            promise_id="approval",
            field="value",
            outcome="resolved",
        ) == {"token": SENTINEL}


async def test_large_value_is_protected() -> None:
    codec = _codec()
    value = {"blob": SENTINEL + "x" * 200_000}
    encoded = codec.encode(value, promise_id="large", field="value")

    assert encoded.headers is not None
    assert encoded.headers["durable-nats:key-alias"] == "k2"
    _assert_sentinel_absent(encoded.model_dump())
    assert codec.decode(encoded, promise_id="large", field="value") == value


class _SignalCaptureNetwork(LocalNetwork):
    def __init__(self) -> None:
        super().__init__()
        self.payload: dict[str, Any] | None = None
        self.payloads: list[dict[str, Any]] = []

    async def send(self, envelope: Any) -> Any:
        if envelope.kind == "signal.send":
            self.payload = envelope.data["payload"]
            self.payloads.append(self.payload)
            return ResponseEnvelope(
                kind="signal.send",
                head=ResponseHead(corrId="c", status=200, version=VERSION),
                data={
                    "receipt": {
                        "inbox": envelope.data["inbox"],
                        "signal": envelope.data["signal"],
                        "messageId": envelope.data["messageId"],
                        "state": "pending",
                        "payloadHash": "hash",
                        "sequence": 1,
                        "deliveryCount": 0,
                        "generation": 1,
                    },
                    "duplicate": False,
                    "activeGeneration": 1,
                },
            )
        return await super().send(envelope)


async def test_signal_payload_is_protected() -> None:
    network = _SignalCaptureNetwork()
    codec = _codec()
    signals = Signals(network, codec)

    await signals.send(
        inbox="inbox",
        signal="approval",
        message_id="message",
        payload={"token": SENTINEL},
    )

    assert network.payload is not None
    _assert_sentinel_absent(network.payload)
    value = Value.model_validate(network.payload)
    binding = make_signal_binding("inbox", "approval", "message")
    assert codec.decode(
        value,
        promise_id="signal-context",
        field="signal",
        signal_binding=binding,
    ) == {"token": SENTINEL}
    with pytest.raises(AuthenticationFailed):
        codec.decode(
            value,
            promise_id="inbox",
            field="value",
            outcome="resolved",
        )


async def test_repeated_protected_signal_send_has_identical_wire_payload() -> None:
    network = _SignalCaptureNetwork()
    signals = Signals(network, _codec())

    await signals.send(
        inbox="inbox",
        signal="approval",
        message_id="message",
        payload={"token": SENTINEL},
    )
    await signals.send(
        inbox="inbox",
        signal="approval",
        message_id="message",
        payload={"token": SENTINEL},
    )

    assert len(network.payloads) == 2
    assert network.payloads[0] == network.payloads[1]


async def test_signal_send_refuses_a_prebuilt_value_in_a_protected_origin() -> None:
    network = _SignalCaptureNetwork()
    signals = Signals(network, _codec())

    with pytest.raises(UnsupportedEnvelope) as caught:
        await signals.send(
            inbox="inbox",
            signal="approval",
            message_id="message",
            payload=Value(data="clear"),
        )

    assert caught.value.reason == "invalid_value"
    assert network.payload is None


class _SignalReceiveNetwork(LocalNetwork):
    def __init__(self, payload: dict[str, Any], *, message_id: str = "message") -> None:
        super().__init__()
        self._payload = payload
        self._message_id = message_id

    async def send(self, envelope: Any) -> Any:
        if envelope.kind == "signal.receive":
            return ResponseEnvelope(
                kind="signal.receive",
                head=ResponseHead(corrId="c", status=200, version=VERSION),
                data={
                    "message": {
                        "inbox": envelope.data["inbox"],
                        "signal": envelope.data["signal"],
                        "messageId": self._message_id,
                        "state": "pending",
                        "payloadHash": "hash",
                        "sequence": 1,
                        "deliveryCount": 0,
                        "generation": 1,
                        "payload": self._payload,
                    },
                    "waiting": False,
                    "activeGeneration": 1,
                },
            )
        return await super().send(envelope)


async def test_signal_receive_payload_is_protected() -> None:
    codec = _codec()
    sealed = codec.encode(
        {"token": SENTINEL},
        promise_id="signal-context",
        field="signal",
        signal_binding=make_signal_binding("inbox", "approval", "message"),
    )
    signals = Signals(
        _SignalReceiveNetwork(sealed.model_dump_wire()), codec
    )

    result = await signals.receive(inbox="inbox", signal="approval")

    assert result.message is not None
    assert result.message.payload == {"token": SENTINEL}


async def test_signal_receive_rejects_payload_bound_to_another_message() -> None:
    codec = _codec()
    sealed = codec.encode(
        {"token": SENTINEL},
        promise_id="signal-context",
        field="signal",
        signal_binding=make_signal_binding("inbox", "approval", "other"),
    )
    signals = Signals(
        _SignalReceiveNetwork(sealed.model_dump_wire()), codec
    )

    with pytest.raises(AuthenticationFailed):
        await signals.receive(inbox="inbox", signal="approval")


async def test_rotation_and_restore_keep_old_values_readable() -> None:
    old_config = protection_config(ORIGIN, current="pp-test-a")
    old_codec = _codec(old_config)
    old_value = old_codec.encode(
        {"secret": SENTINEL}, promise_id="old", field="value"
    )
    old_wire = old_value.model_dump_wire()

    rotated = _codec(protection_config(ORIGIN, current="pp-test.b"))
    assert rotated.decode(
        old_value, promise_id="old", field="value", outcome="resolved"
    ) == {"secret": SENTINEL}
    assert old_value.model_dump_wire() == old_wire

    new_value = rotated.encode(
        {"secret": "new"}, promise_id="new", field="value"
    )
    assert old_value.headers is not None
    assert new_value.headers is not None
    assert old_value.headers["durable-nats:key-alias"] == "pp-test-a"
    assert new_value.headers["durable-nats:key-alias"] == "pp-test.b"

    receipt = restore_receipt(
        ORIGIN, [("value", old_value), ("value", new_value)]
    )
    assert [entry["alias"] for entry in receipt["requiredKeys"]] == [
        "pp-test-a",
        "pp-test.b",
    ]
    assert receipt["oldKeysReadOnly"] is True


async def test_missing_old_key_parks_without_running_or_retrying() -> None:
    old_config = _config(
        current="k1",
        keys={
            "k1": KeyEntry(_key(1), _key(2), read_only=False),
            "k2": KeyEntry(_key(3), _key(4), read_only=True),
        },
    )
    async with Client.local(group=ORIGIN, payload_protection=old_config) as client:
        calls: list[int] = []

        def workflow(ctx: Any) -> str:
            calls.append(1)
            return "done"

        worker = Worker(
            client._network,
            ORIGIN,
            "worker-b",
            payload_protection=_config(
                current="k2",
                keys={"k2": KeyEntry(_key(3), _key(4), read_only=False)},
            ),
        )
        worker.register("workflow", workflow)
        _seed_task(client, "run", "workflow", [])

        await worker._handle_message(_execute("run"))

        promise = await client.promises.get("run")
        assert promise.is_pending
        assert calls == []
        assert worker.retry_attempt("run") == 0
        assert worker._parked_tasks == {"run": "key_not_found"}


async def test_wrong_key_under_known_alias_is_authentication_failure() -> None:
    async with Client.local(group=ORIGIN, payload_protection=_config()) as client:
        calls: list[int] = []

        def workflow(ctx: Any) -> str:
            calls.append(1)
            return "done"

        worker = Worker(
            client._network,
            ORIGIN,
            "worker-b",
            payload_protection=_config(
                current="k2",
                keys={
                    "k2": KeyEntry(_key(9), _key(8), read_only=False),
                },
            ),
        )
        worker.register("workflow", workflow)
        _seed_task(client, "run", "workflow", [])

        await worker._handle_message(_execute("run"))

        assert calls == []
        assert worker.retry_attempt("run") == 0
        assert worker._parked_tasks == {"run": "authentication_failed"}
        with pytest.raises(AuthenticationFailed):
            _codec(
                _config(
                    current="k2",
                    keys={
                        "k2": KeyEntry(_key(9), _key(8), read_only=False),
                    },
                )
            ).decode(
                (await client.promises.get("run")).param,
                promise_id="run",
                field="param",
            )


async def test_child_result_decode_failure_parks_the_parent() -> None:
    old_config = _config(
        current="k1",
        keys={
            "k1": KeyEntry(_key(1), _key(2), read_only=False),
            "k2": KeyEntry(_key(3), _key(4), read_only=True),
        },
    )
    old_codec = _codec(old_config)
    async with Client.local(group=ORIGIN, payload_protection=_config()) as client:
        calls: list[int] = []

        def child(ctx: Any) -> str:
            calls.append(1)
            return "child"

        def workflow(ctx: Any) -> Any:
            yield ctx.step(child)

        worker = Worker(
            client._network,
            ORIGIN,
            "worker-b",
            payload_protection=_config(
                current="k2",
                keys={"k2": KeyEntry(_key(3), _key(4), read_only=False)},
            ),
        )
        worker.register("child", child)
        worker.register("workflow", workflow)
        _seed_task(client, "run", "workflow", [])

        codec = _codec()
        child_param = codec.encode(
            {"func": "child", "args": [], "kwargs": {}},
            promise_id="run/0",
            field="param",
        )
        child_value = old_codec.encode(
            {"secret": SENTINEL}, promise_id="run/0", field="value"
        )
        now = int(time.time() * 1000)
        client._network._promises["run/0"] = {
            "id": "run/0",
            "state": "resolved",
            "param": child_param.model_dump_wire(),
            "value": child_value.model_dump_wire(),
            "tags": {
                "workflow:fn": "child",
                "workflow:parent": "run",
                "workflow:args": codec.fingerprint({"args": [], "kwargs": {}}),
            },
            "timeoutAt": now + 3_600_000,
            "createdAt": now,
        }

        await worker._handle_message(_execute("run"))

        assert calls == []
        assert (await client.promises.get("run")).is_pending
        assert worker.retry_attempt("run") == 0
        assert worker._parked_tasks == {"run": "key_not_found"}


async def test_replay_uses_the_configured_keyring() -> None:
    async with Client.local(group=ORIGIN, payload_protection=_config()) as client:
        def child(ctx: Any, value: Any) -> Any:
            return value + 1

        def workflow(ctx: Any, value: Any) -> Any:
            return (yield ctx.step(child, value))

        worker = client.worker()
        worker.register("child", child)
        worker.register("workflow", workflow)
        _seed_task(client, "run", "workflow", [1])
        await worker._handle_message(_execute("run"))

        report = await replay(
            client._network,
            {"workflow": workflow, "child": child},
            "run",
            payload_protection=_config(),
            origin=ORIGIN,
        )

        assert isinstance(report.outcome, Completed)
        assert report.outcome.matches_stored is True
        assert report.outcome.value == 2


async def test_client_created_param_opens_with_param_field() -> None:
    async with Client.local(group=ORIGIN, payload_protection=_config()) as client:
        await client.promises.create(
            "run-created",
            param={"func": "workflow", "args": [SENTINEL], "kwargs": {}},
        )

        stored = await client.promises.get("run-created")
        codec = _codec()
        assert codec.decode(
            stored.param, promise_id="run-created", field="param"
        ) == {"func": "workflow", "args": [SENTINEL], "kwargs": {}}
        with pytest.raises(AuthenticationFailed):
            codec.decode(
                stored.param,
                promise_id="run-created",
                field="value",
                outcome="resolved",
            )

        def workflow(ctx: Any, value: Any) -> Any:
            return {"echo": value}

        report = await replay(
            client._network,
            {"workflow": workflow},
            "run-created",
            payload_protection=_config(),
            origin=ORIGIN,
        )

        assert isinstance(report.outcome, Completed)
        assert report.outcome.value == {"echo": SENTINEL}


async def test_protected_schedule_create_is_refused_before_write() -> None:
    network = LocalNetwork()
    codec = _codec()
    before = len(network._promises)

    with pytest.raises(UnsupportedEnvelope) as caught:
        await Schedules(network, codec).create(
            "schedule",
            "* * * * *",
            "promise-{{.timestamp}}",
            promise_param={"secret": SENTINEL},
        )

    assert caught.value.reason == "schedule_binding_unsupported"
    assert len(network._promises) == before


async def test_protected_tags_reject_unkeyed_argument_digests() -> None:
    codec = _codec()

    with pytest.raises(UnsupportedEnvelope) as caught:
        codec.validate_tags({"workflow:args": "0" * 64})

    assert caught.value.reason == "invalid_fingerprint"


async def test_explicit_null_and_empty_values_are_not_clear_markers() -> None:
    codec = _codec()
    for value in (None, "", {}, []):
        encoded = codec.encode(value, promise_id="empty", field="value")
        assert encoded.data
        assert encoded.headers is not None
        assert encoded.headers["durable-nats:key-alias"] == "k2"
        assert codec.decode(
            encoded, promise_id="empty", field="value", outcome="resolved"
        ) == value

    with pytest.raises(KeyNotFound):
        _codec(
            _config(
                current="k1",
                keys={"k1": KeyEntry(_key(1), _key(2), read_only=False)},
            )
        ).decode(
            codec.encode(None, promise_id="empty", field="value"),
            promise_id="empty",
            field="value",
            outcome="resolved",
        )


async def test_default_resolve_and_reject_are_valid_protected_values() -> None:
    async with Client.local(group=ORIGIN, payload_protection=_config()) as client:
        await client.promises.create("resolved")
        await client.promises.resolve("resolved")
        resolved = await client.promises.get("resolved")

        await client.promises.create("rejected")
        await client.promises.reject("rejected")
        rejected = await client.promises.get("rejected")

        codec = _codec()
        assert codec.decode(
            resolved.value,
            promise_id="resolved",
            field="value",
            outcome="resolved",
        ) is None
        failure = codec.decode(
            rejected.value,
            promise_id="rejected",
            field="value",
            outcome="rejected",
        )
        assert failure["name"] == "NoneType"
        assert failure["message"] == "None"
        assert rejected.value.headers is not None
        assert rejected.value.headers["workflow:error"] == "application"
