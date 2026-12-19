"""Regression coverage for the debug.tick request envelope."""

from __future__ import annotations

import json
from types import SimpleNamespace
from typing import cast

from durable_nats_sdk.network import NatsNetwork
from durable_nats_sdk.wire import Envelope
from tests.test_race_live import _debug_tick


class _RecordingNetwork:
    def __init__(self) -> None:
        self.sent: list[Envelope] = []

    async def send(self, env: Envelope) -> SimpleNamespace:
        self.sent.append(env)
        return SimpleNamespace(head=SimpleNamespace(status=200))


async def test_debug_tick_keeps_time_in_data_and_out_of_head() -> None:
    network = _RecordingNetwork()

    await _debug_tick(cast(NatsNetwork, network), 1_700_000_000_000)

    (env,) = network.sent
    payload = json.loads(env.to_bytes())
    assert payload["kind"] == "debug.tick"
    assert payload["data"] == {"time": 1_700_000_000_000}
    assert "workflow:debug_time" not in payload["head"]
