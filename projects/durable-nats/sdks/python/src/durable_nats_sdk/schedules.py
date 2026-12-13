"""High-level `Schedules` namespace for managing durable schedules.

Exposes `create`, `get`, and `delete` on top of the network transport.
"""

from __future__ import annotations

import time
from typing import Any

from durable_nats_sdk.codec import Codec
from durable_nats_sdk.errors import UnsupportedEnvelope
from durable_nats_sdk.network import Network, ServerError
from durable_nats_sdk.wire import (
    Envelope,
    Head,
    Schedule,
    ScheduleCreateData,
    Value,
    VERSION,
)


def _now_ms() -> int:
    return int(time.time() * 1000)


def _make_envelope(kind: str, data: dict[str, Any]) -> Envelope:
    return Envelope(
        kind=kind,
        head=Head(**{"corrId": "", "version": VERSION, "workflow:origin": ""}),
        data=data,
    )


class Schedules:
    """Namespace for schedule CRUD operations.

    Usage::

        schedule = await client.schedules.create(
            id="my-schedule",
            cron="* * * * *",
            promise_id="my-promise-{{.timestamp}}",
            promise_timeout_ms=3600_000,
        )
    """

    def __init__(self, network: Network, codec: Codec) -> None:
        self._network = network
        self._codec = codec

    async def create(
        self,
        id: str,
        cron: str,
        promise_id: str,
        promise_timeout_ms: int | None = None,
        promise_param: Any = None,
        promise_tags: dict[str, str] | None = None,
    ) -> Schedule:
        """Create a new schedule.

        Args:
            id: Unique schedule identifier.
            cron: Cron expression (5-field Unix cron, e.g. "*/5 * * * *").
            promise_id: Template for the created promise ID.
                        Supports ``{{.id}}`` and ``{{.timestamp}}`` substitutions.
            promise_timeout_ms: Promise timeout in milliseconds from creation.
                                Defaults to 24 hours.
            promise_param: Optional parameter to encode into the promise.
            promise_tags: Optional tags for the created promise.
        """
        if getattr(self._codec, "protected", False):
            raise UnsupportedEnvelope(
                "schedule_binding_unsupported",
                origin=getattr(self._codec, "origin", None),
            )
        encoded_param = self._codec.encode(promise_param) if promise_param is not None else Value()
        timeout = promise_timeout_ms if promise_timeout_ms is not None else 24 * 3600 * 1000

        create_data = ScheduleCreateData(
            id=id,
            cron=cron,
            promiseId=promise_id,
            promiseTimeout=timeout,
            promiseParam=encoded_param,
            promiseTags=promise_tags or {},
        )
        env = _make_envelope("schedule.create", create_data.to_dict())
        resp = await self._network.send(env)
        return Schedule.model_validate(resp.data["schedule"])

    async def get(self, id: str) -> Schedule:
        """Retrieve a schedule by ID."""
        env = _make_envelope("schedule.get", {"id": id})
        resp = await self._network.send(env)
        return Schedule.model_validate(resp.data["schedule"])

    async def delete(self, id: str) -> None:
        """Delete a schedule by ID."""
        env = _make_envelope("schedule.delete", {"id": id})
        await self._network.send(env)
