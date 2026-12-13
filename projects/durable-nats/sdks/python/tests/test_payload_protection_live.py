"""Live broker check that protected Values do not expose application data."""

from __future__ import annotations

import base64
import json
import time
from typing import Any

import pytest

from durable_nats_sdk.client import Client
from durable_nats_sdk.codec import ProtectedCodec
from durable_nats_sdk.network import NatsNetwork
from durable_nats_sdk.protection import PayloadProtection
from durable_nats_sdk.signals import Signals
from durable_nats_sdk.wire import Envelope, Head, VERSION

from tests.live_harness import _E2E_ENABLED, _SKIP_MSG, live_engine_factory

pytestmark = [
    pytest.mark.asyncio,
    pytest.mark.skipif(not _E2E_ENABLED, reason=_SKIP_MSG),
]


async def test_disposable_broker_snapshot_has_no_clear_sentinel(
    live_engine_factory: Any,
) -> None:
    engine = live_engine_factory(extra_args=["--debug"])
    group = f"payload-protection-{time.time_ns()}"
    promise_id = f"protected-{time.time_ns()}"
    sentinel = f"LIVE-SENTINEL-{time.time_ns()}"
    protection = PayloadProtection(
        {
            group: {
                "current": "live",
                "keys": {
                    "live": {
                        "encryptionKey": bytes(range(32)),
                        "fingerprintKey": bytes(range(32, 64)),
                        "readOnly": False,
                    }
                },
            }
        }
    )
    network = await NatsNetwork.connect(engine.nats_url, group)
    client = Client(network, group, "payload-protection-live", payload_protection=protection)
    try:
        await client.promises.create(
            promise_id, param={"secret": sentinel, "nested": [sentinel]}
        )
        await client.promises.resolve(
            promise_id, value={"secret": sentinel, "nested": [sentinel]}
        )

        response = await network.send(
            Envelope(
                kind="debug.snap",
                head=Head(corrId="", version=VERSION),
                data={},
            )
        )
        assert response.head.status == 200
        rendered = json.dumps(response.data)
        assert sentinel not in rendered
        for value in (
            sentinel.encode(),
            base64.urlsafe_b64encode(sentinel.encode()).rstrip(b"="),
            base64.b64encode(sentinel.encode()),
        ):
            assert value.decode() not in rendered

        stored = await client.promises.get(promise_id)
        assert stored.param.headers is not None
        assert stored.value.headers is not None
        assert stored.param.headers["durable-nats:key-alias"] == "live"
        assert stored.value.headers["durable-nats:key-alias"] == "live"
        codec = client._codec
        assert codec.decode(
            stored.param, promise_id=promise_id, field="param"
        ) == {"secret": sentinel, "nested": [sentinel]}
        assert codec.decode(
            stored.value,
            promise_id=promise_id,
            field="value",
            outcome="resolved",
        ) == {"secret": sentinel, "nested": [sentinel]}
    finally:
        await client.close()


async def test_protected_signal_round_trips_without_a_clear_sentinel(
    live_engine_factory: Any,
) -> None:
    engine = live_engine_factory(extra_args=["--debug"])
    group = f"payload-protection-signal-{time.time_ns()}"
    inbox = f"inbox-{time.time_ns()}"
    sentinel = f"LIVE-SIGNAL-SENTINEL-{time.time_ns()}"
    protection = PayloadProtection(
        {
            group: {
                "current": "live",
                "keys": {
                    "live": {
                        "encryptionKey": bytes(range(32)),
                        "fingerprintKey": bytes(range(32, 64)),
                        "readOnly": False,
                    }
                },
            }
        }
    )
    network = await NatsNetwork.connect(engine.nats_url, group)
    signals = Signals(network, ProtectedCodec(group, protection))
    try:
        sent = await signals.send(
            inbox=inbox,
            signal="approval",
            message_id="m-1",
            payload={"secret": sentinel},
        )
        assert sent.duplicate is False

        retried = await signals.send(
            inbox=inbox,
            signal="approval",
            message_id="m-1",
            payload={"secret": sentinel},
        )
        assert retried.duplicate is True

        response = await network.send(
            Envelope(
                kind="debug.snap",
                head=Head(corrId="", version=VERSION),
                data={},
            )
        )
        assert response.head.status == 200
        rendered = json.dumps(response.data)
        for value in (
            sentinel.encode(),
            base64.urlsafe_b64encode(sentinel.encode()).rstrip(b"="),
            base64.b64encode(sentinel.encode()),
        ):
            assert value.decode() not in rendered

        await signals.bind(
            inbox=inbox, generation=1, task_id=f"task-{time.time_ns()}"
        )
        received = await signals.receive(
            inbox=inbox, signal="approval", generation=1, cursor=0
        )
        assert received.message is not None
        assert received.message.payload == {"secret": sentinel}
    finally:
        await network.close()
