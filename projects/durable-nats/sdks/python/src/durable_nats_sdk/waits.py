"""One-time external waits for workflows and their callers.

An external wait is a durable promise created with ``workflow:external=true``
and an application-supplied ID. The workflow side yields
``ctx.external(wait_id)``; the caller side settles it with
``client.waits.resolve(...)`` or ``client.waits.reject(...)``. The first
settlement wins and is returned unchanged on every later replay or
settlement.
"""

from __future__ import annotations

from dataclasses import dataclass
from enum import StrEnum
from typing import TYPE_CHECKING, Any

from durable_nats_sdk.errors import NotExternalError
from durable_nats_sdk.network import ServerError, UnknownReplyError
from durable_nats_sdk.wire import DurablePromise, PromiseCreateData, Value

if TYPE_CHECKING:
    from durable_nats_sdk.client import Promises

EXTERNAL_WAIT_TAG = "workflow:external"
EXTERNAL_WAIT_TIMEOUT_AT = 2**53 - 1
_MAX_SAFE_INTEGER = 2**53 - 1


@dataclass(frozen=True, slots=True)
class ExternalWaitId:
    """Validated ID of a one-time external wait."""

    value: str

    def __post_init__(self) -> None:
        if not isinstance(self.value, str):
            raise TypeError("external wait id must be a string")
        if not self.value:
            raise ValueError("external wait id must not be empty")

    @classmethod
    def parse(cls, value: str) -> ExternalWaitId:
        return cls(value)

    def __str__(self) -> str:
        return self.value


class Settlement(StrEnum):
    RESOLVED = "resolved"
    REJECTED = "rejected"


def validate_timeout_at(value: int) -> int:
    if isinstance(value, bool) or not isinstance(value, int):
        raise TypeError(f"external wait timeout_at must be an integer, got {value!r}")
    if not -_MAX_SAFE_INTEGER <= value <= _MAX_SAFE_INTEGER:
        raise ValueError(
            f"external wait timeout_at must be a safe integer, got {value}"
        )
    return value


def external_wait_create_data(
    wait_id: ExternalWaitId,
    timeout_at: int = EXTERNAL_WAIT_TIMEOUT_AT,
) -> PromiseCreateData:
    """The single create shape shared by the context and client helpers."""
    return PromiseCreateData(
        id=wait_id.value,
        timeout_at=validate_timeout_at(timeout_at),
        param=Value(headers={}, data=""),
        tags={EXTERNAL_WAIT_TAG: "true"},
    )


def is_external_wait(promise: DurablePromise) -> bool:
    return promise.tags.get(EXTERNAL_WAIT_TAG) == "true"


def _require_external_wait(promise: DurablePromise) -> None:
    if not is_external_wait(promise):
        raise NotExternalError(promise.id)


class Waits:
    """Client-side settlement for one-time external waits.

    Resolving or rejecting creates the external promise first when necessary,
    which makes an approval that arrives before the workflow starts durable.
    Settlement is first-write-wins: later calls return the already stored
    outcome without changing it.
    """

    def __init__(self, promises: Promises) -> None:
        self._promises = promises

    async def get(self, wait_id: str) -> DurablePromise:
        """Fetch the promise backing an external wait."""
        promise = await self._promises.get(ExternalWaitId.parse(wait_id).value)
        _require_external_wait(promise)
        return promise

    async def settle(
        self,
        wait_id: str,
        value: Any = None,
        *,
        timeout_at: int = EXTERNAL_WAIT_TIMEOUT_AT,
    ) -> DurablePromise:
        """Resolve a wait. Alias for resolve(), matching the wire operation."""
        return await self._write(
            ExternalWaitId.parse(wait_id), Settlement.RESOLVED, value, timeout_at
        )

    async def resolve(
        self,
        wait_id: str,
        value: Any = None,
        *,
        timeout_at: int = EXTERNAL_WAIT_TIMEOUT_AT,
    ) -> DurablePromise:
        """Resolve a wait with a value."""
        return await self._write(
            ExternalWaitId.parse(wait_id), Settlement.RESOLVED, value, timeout_at
        )

    async def reject(
        self,
        wait_id: str,
        reason: Any = None,
        *,
        timeout_at: int = EXTERNAL_WAIT_TIMEOUT_AT,
    ) -> DurablePromise:
        """Reject a wait with a reason."""
        return await self._write(
            ExternalWaitId.parse(wait_id), Settlement.REJECTED, reason, timeout_at
        )

    async def _write(
        self,
        wait_id: ExternalWaitId,
        settlement: Settlement,
        value: Any,
        timeout_at: int,
    ) -> DurablePromise:
        existing = await self._find(wait_id)
        if existing is None:
            existing = await self._promises._create_data(
                external_wait_create_data(wait_id, timeout_at)
            )
        _require_external_wait(existing)
        if settlement is Settlement.RESOLVED:
            return await self._promises.resolve(wait_id.value, value)
        return await self._promises.reject(wait_id.value, value)

    async def _find(self, wait_id: ExternalWaitId) -> DurablePromise | None:
        try:
            return await self._promises.get(wait_id.value)
        except ServerError as e:
            if e.status == 404 and not isinstance(e, UnknownReplyError):
                return None
            raise
