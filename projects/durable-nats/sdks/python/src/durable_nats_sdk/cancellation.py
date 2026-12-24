"""Durable run cancellation records and client operations.

Cancellation is an additive control-plane surface. A caller records one
durable cancellation intent per run, reads the retained outcome, and may
reconcile external effects after a worker reports what it observed.
"""

from __future__ import annotations

import asyncio
import logging
import secrets
import threading
from dataclasses import dataclass
from typing import Any, Callable, Literal

from pydantic import BaseModel, ConfigDict, Field, field_validator

from durable_nats_sdk.errors import (
    AckConflictError,
    CancellationError,
    CancelIdConflictError,
    CleanupHookAlreadyRegisteredError,
    ReconcileConflictError,
    RunCanceledError,
    cancellation_error_from_reply,
)
from durable_nats_sdk.network import Network, ServerError, is_infrastructure_error
from durable_nats_sdk.wire import DurablePromise, Envelope, Head, VERSION

logger = logging.getLogger(__name__)

CANCEL_REASON_VERSION = 1
CANCEL_SEND_ATTEMPTS = 3

CancelCertainty = Literal["none", "completed", "unknown"]
CleanupOutcome = Literal["completed", "failed", "skipped", "timed_out"]
ReconcileOutcome = Literal["no_effect", "effect_kept", "effect_reverted"]


class CancelReason(BaseModel):
    model_config = ConfigDict(populate_by_name=True, extra="ignore")

    version: int = CANCEL_REASON_VERSION
    code: str = ""
    detail: str = ""
    requester: str | None = None
    requester_authenticated: bool = Field(default=False, alias="requesterAuthenticated")
    requested_at: int = Field(default=0, alias="requestedAt")

    @property
    def requesterAuthenticated(self) -> bool:
        return self.requester_authenticated

    @property
    def requestedAt(self) -> int:
        return self.requested_at


class CancelLease(BaseModel):
    model_config = ConfigDict(populate_by_name=True, extra="ignore")

    pid: str = ""
    version: int = 0


class CancelEffect(BaseModel):
    model_config = ConfigDict(populate_by_name=True, extra="ignore")

    certainty: CancelCertainty = "unknown"
    evidence: str | None = None

    @field_validator("evidence")
    @classmethod
    def _validate_evidence(cls, value: str | None) -> str | None:
        if value is None:
            return None
        if "\x00" in value:
            raise ValueError("effect evidence must not contain null bytes")
        if len(value.encode("utf-8")) > 2048:
            raise ValueError("effect evidence must be at most 2048 bytes")
        return value


class CancelCleanup(BaseModel):
    model_config = ConfigDict(populate_by_name=True, extra="ignore")

    outcome: CleanupOutcome = "skipped"


class CancelWorkerAck(BaseModel):
    model_config = ConfigDict(populate_by_name=True, extra="ignore")

    pid: str = ""
    version: int = 0
    effect: CancelEffect = Field(default_factory=CancelEffect)
    cleanup: CancelCleanup = Field(default_factory=CancelCleanup)
    acknowledged_at: int = Field(default=0, alias="acknowledgedAt")

    @property
    def acknowledgedAt(self) -> int:
        return self.acknowledged_at


class CancelChildSummary(BaseModel):
    model_config = ConfigDict(populate_by_name=True, extra="ignore")

    id: str = ""
    state: str = ""
    canceled: bool = False
    cancel_id: str | None = Field(default=None, alias="cancelId")
    stage: str | None = None

    @property
    def cancelId(self) -> str | None:
        return self.cancel_id


class CancelDetachedSummary(BaseModel):
    model_config = ConfigDict(populate_by_name=True, extra="ignore")

    id: str = ""
    state: str = ""


class CancelReconciliation(BaseModel):
    model_config = ConfigDict(populate_by_name=True, extra="ignore")

    outcome: ReconcileOutcome = "no_effect"
    evidence: str = ""
    reconciled_at: int = Field(default=0, alias="reconciledAt")

    @property
    def reconciledAt(self) -> int:
        return self.reconciled_at


class CancellationRecord(BaseModel):
    model_config = ConfigDict(populate_by_name=True, extra="ignore")

    id: str = ""
    cancel_id: str = Field(default="", alias="cancelId")
    root_id: str = Field(default="", alias="rootId")
    root_cancel_id: str = Field(default="", alias="rootCancelId")
    stage: str = ""
    winner: str = ""
    reason: CancelReason = Field(default_factory=CancelReason)
    lease: CancelLease | None = None
    worker: CancelWorkerAck | None = None
    effect: CancelEffect = Field(default_factory=CancelEffect)
    children: list[CancelChildSummary] = Field(default_factory=list)
    detached: list[CancelDetachedSummary] = Field(default_factory=list)
    children_truncated: bool = Field(default=False, alias="childrenTruncated")
    detached_truncated: bool = Field(default=False, alias="detachedTruncated")
    accepted_at: int = Field(default=0, alias="acceptedAt")
    worker_observed_at: int | None = Field(default=None, alias="workerObservedAt")
    acknowledged_at: int | None = Field(default=None, alias="acknowledgedAt")
    reconciled_at: int | None = Field(default=None, alias="reconciledAt")
    reconciliation: CancelReconciliation | None = None
    root_state: str = Field(default="", alias="rootState")
    settled_at: int | None = Field(default=None, alias="settledAt")
    intent_digest: str = Field(default="", alias="intentDigest")
    ack_digest: str | None = Field(default=None, alias="ackDigest")
    reconcile_digest: str | None = Field(default=None, alias="reconcileDigest")

    @property
    def cancelId(self) -> str:
        return self.cancel_id

    @property
    def rootId(self) -> str:
        return self.root_id

    @property
    def rootCancelId(self) -> str:
        return self.root_cancel_id

    @property
    def childrenTruncated(self) -> bool:
        return self.children_truncated

    @property
    def detachedTruncated(self) -> bool:
        return self.detached_truncated

    @property
    def acceptedAt(self) -> int:
        return self.accepted_at

    @property
    def workerObservedAt(self) -> int | None:
        return self.worker_observed_at

    @property
    def acknowledgedAt(self) -> int | None:
        return self.acknowledged_at

    @property
    def reconciledAt(self) -> int | None:
        return self.reconciled_at

    @property
    def rootState(self) -> str:
        return self.root_state

    @property
    def settledAt(self) -> int | None:
        return self.settled_at

    @property
    def intentDigest(self) -> str:
        return self.intent_digest

    @property
    def ackDigest(self) -> str | None:
        return self.ack_digest

    @property
    def reconcileDigest(self) -> str | None:
        return self.reconcile_digest


class CancellationNotice(BaseModel):
    model_config = ConfigDict(populate_by_name=True, extra="ignore")

    id: str = ""
    cancel_id: str = Field(default="", alias="cancelId")
    stage: str = ""
    reason: CancelReason = Field(default_factory=CancelReason)
    lease: CancelLease | None = None
    effect: CancelEffect = Field(default_factory=CancelEffect)
    accepted_at: int = Field(default=0, alias="acceptedAt")
    worker_observed_at: int | None = Field(default=None, alias="workerObservedAt")

    @property
    def cancelId(self) -> str:
        return self.cancel_id

    @property
    def acceptedAt(self) -> int:
        return self.accepted_at

    @property
    def workerObservedAt(self) -> int | None:
        return self.worker_observed_at


@dataclass(frozen=True, slots=True)
class CancellationResult:
    """The cancellation record and the root promise returned by an operation."""

    cancellation: CancellationRecord
    promise: DurablePromise
    created: bool | None = None

    @property
    def record(self) -> CancellationRecord:
        return self.cancellation

    @property
    def root_promise(self) -> DurablePromise:
        return self.promise


CleanupEffect = CancelEffect

CleanupHook = Callable[[], Any]


class CancellationState:
    """Synchronous cancellation observation shared by a worker and context."""

    def __init__(
        self,
        run_id: str,
        *,
        on_observe: Callable[[], None] | None = None,
    ) -> None:
        self.run_id = run_id
        self.on_observe = on_observe
        self._event = threading.Event()
        self._lock = threading.Lock()
        self._notice: CancellationNotice | None = None
        self._record: CancellationRecord | None = None
        self._parent_id: str | None = None
        self._cleanup_hook: CleanupHook | None = None
        self._cleanup_scheduled = False
        self._ack_started = False
        self._late_discovery_started = False
        self.cleanup_task: asyncio.Task[None] | None = None

    @property
    def canceled(self) -> bool:
        return self._event.is_set()

    @property
    def event(self) -> threading.Event:
        """A synchronous signal that is set when cancellation is observed."""
        return self._event

    @property
    def is_canceled(self) -> bool:
        return self.canceled

    @property
    def cancellation(self) -> CancellationNotice | CancellationRecord | None:
        return self._record if self._record is not None else self._notice

    @property
    def record(self) -> CancellationRecord | None:
        return self._record

    @property
    def notice(self) -> CancellationNotice | None:
        return self._notice

    @property
    def parent_id(self) -> str | None:
        return self._parent_id

    def observe(
        self,
        value: CancellationNotice | CancellationRecord | None = None,
        *,
        parent_id: str | None = None,
    ) -> bool:
        with self._lock:
            if isinstance(value, CancellationRecord):
                self._record = value
            elif isinstance(value, CancellationNotice):
                self._notice = value
            if parent_id is not None:
                self._parent_id = parent_id
            if self._event.is_set():
                return False
            self._event.set()
            callback = self.on_observe
        if callback is not None:
            try:
                callback()
            except Exception:
                logger.exception(
                    "cancellation observation callback failed run_id=%s",
                    self.run_id,
                )
        return True

    def raise_if_canceled(self, run_id: str | None = None) -> None:
        if self._event.is_set():
            raise RunCanceledError(
                run_id or self.run_id,
                parent_id=self._parent_id,
                notice=self.cancellation,
            )

    def register_cleanup_hook(self, hook: CleanupHook) -> CleanupHook:
        if not callable(hook):
            raise TypeError("cleanup hook must be callable")
        with self._lock:
            if self._cleanup_hook is not None:
                raise CleanupHookAlreadyRegisteredError(self.run_id)
            self._cleanup_hook = hook
        return hook

    @property
    def cleanup_hook(self) -> CleanupHook | None:
        with self._lock:
            return self._cleanup_hook

    def begin_cleanup(self) -> bool:
        with self._lock:
            if self._cleanup_scheduled:
                return False
            self._cleanup_scheduled = True
            return True

    def begin_ack(self) -> bool:
        with self._lock:
            if self._ack_started:
                return False
            self._ack_started = True
            return True

    def begin_late_discovery(self) -> bool:
        with self._lock:
            if self._late_discovery_started:
                return False
            self._late_discovery_started = True
            return True


def _make_envelope(kind: str, data: dict[str, Any]) -> Envelope:
    return Envelope(
        kind=kind,
        head=Head(corrId="", version=VERSION, **{"workflow:origin": ""}),
        data=data,
    )


def _validate_text(
    name: str,
    value: object,
    *,
    maximum: int,
    allow_empty: bool,
) -> str:
    if not isinstance(value, str):
        raise TypeError(f"{name} must be a string")
    if not allow_empty and not value:
        raise ValueError(f"{name} must not be empty")
    if "\x00" in value:
        raise ValueError(f"{name} must not contain null bytes")
    if len(value.encode("utf-8")) > maximum:
        raise ValueError(f"{name} must be at most {maximum} bytes")
    return value


async def _send_with_retry(network: Network, envelope: Envelope) -> Any:
    delay = 0.01
    for attempt in range(CANCEL_SEND_ATTEMPTS):
        try:
            return await network.send(envelope)
        except ServerError as exc:
            if not isinstance(exc, CancellationError):
                mapped = cancellation_error_from_reply(
                    exc.status,
                    exc.kind,
                    exc.data,
                    envelope.data,
                )
                if mapped is not None:
                    raise mapped from exc
            if attempt + 1 >= CANCEL_SEND_ATTEMPTS or not is_infrastructure_error(exc):
                raise
        except Exception as exc:
            if attempt + 1 >= CANCEL_SEND_ATTEMPTS or not is_infrastructure_error(exc):
                raise
        await asyncio.sleep(delay)
        delay = min(delay * 2, 0.1)
    raise AssertionError("unreachable")


def _result(response: Any) -> CancellationResult:
    raw_record = response.data.get("cancellation")
    record = (
        raw_record
        if isinstance(raw_record, CancellationRecord)
        else CancellationRecord.model_validate(raw_record)
    )
    promise = DurablePromise.model_validate(response.data["promise"])
    created = response.data.get("created") if "created" in response.data else None
    return CancellationResult(cancellation=record, promise=promise, created=created)


class Cancellations:
    """Namespace for durable run cancellation operations."""

    def __init__(self, network: Network) -> None:
        self._network = network

    async def _send(self, kind: str, data: dict[str, Any]) -> Any:
        return await _send_with_retry(self._network, _make_envelope(kind, data))

    async def _record_after_conflict(self, run_id: str) -> CancellationRecord | None:
        try:
            return (await self.get(run_id)).cancellation
        except Exception:
            return None

    async def cancel(
        self,
        id: str,
        code: str,
        detail: str = "",
        requester: str | None = None,
        cancel_id: str | None = None,
    ) -> CancellationResult:
        """Record cancellation for a run and return the retained record.

        ``cancel_id`` is generated once per call when omitted. Transport
        retries reuse that identity, so a lost reply cannot create a second
        cancellation intent.
        """
        resolved_cancel_id = (
            cancel_id
            if cancel_id is not None
            else secrets.token_hex(16)
        )
        _validate_text("cancel_id", resolved_cancel_id, maximum=256, allow_empty=False)
        _validate_text("code", code, maximum=64, allow_empty=False)
        _validate_text("detail", detail, maximum=1024, allow_empty=True)
        if requester is not None:
            _validate_text("requester", requester, maximum=256, allow_empty=True)
        data: dict[str, Any] = {
            "id": id,
            "cancelId": resolved_cancel_id,
            "reason": {
                "version": CANCEL_REASON_VERSION,
                "code": code,
                "detail": detail,
            },
        }
        if requester is not None:
            data["requester"] = requester
        try:
            response = await self._send("cancel.request", data)
        except CancelIdConflictError as exc:
            if exc.record is None:
                record = await self._record_after_conflict(id)
                if record is not None:
                    raise CancelIdConflictError(
                        exc.status,
                        exc.kind,
                        exc.data,
                        record=record,
                    ) from exc
            raise
        result = _result(response)
        if result.created is None:
            return CancellationResult(
                cancellation=result.cancellation,
                promise=result.promise,
                created=False,
            )
        return result

    request = cancel

    async def get(self, id: str) -> CancellationResult:
        """Read a run's retained cancellation record and root promise."""
        response = await self._send("cancel.get", {"id": id})
        return _result(response)

    read = get

    async def reconcile(
        self,
        id: str,
        outcome: ReconcileOutcome,
        evidence: str = "",
    ) -> CancellationResult:
        """Record the caller's external-effect reconciliation for a run."""
        if outcome not in ("no_effect", "effect_kept", "effect_reverted"):
            raise ValueError(f"unknown reconciliation outcome: {outcome!r}")
        _validate_text("evidence", evidence, maximum=2048, allow_empty=True)
        data = {"id": id, "outcome": outcome, "evidence": evidence}
        try:
            response = await self._send("cancel.reconcile", data)
        except ReconcileConflictError as exc:
            if exc.record is None:
                record = await self._record_after_conflict(id)
                if record is not None:
                    raise ReconcileConflictError(
                        exc.status,
                        exc.kind,
                        exc.data,
                        record=record,
                    ) from exc
            raise
        return _result(response)

    async def _ack(
        self,
        id: str,
        pid: str,
        version: int,
        effect: CancelEffect,
        cleanup: CancelCleanup,
    ) -> CancellationResult | None:
        """Send one worker acknowledgement, retrying transport failures."""
        data = {
            "id": id,
            "pid": pid,
            "version": version,
            "effect": effect.model_dump(exclude_none=True),
            "cleanup": cleanup.model_dump(exclude_none=True),
        }
        try:
            response = await self._send("cancel.ack", data)
        except AckConflictError as exc:
            logger.warning(
                "cancellation acknowledgement conflict run_id=%s: %s",
                id,
                exc,
            )
            return None
        return _result(response)


__all__ = [
    "CANCEL_REASON_VERSION",
    "CANCEL_SEND_ATTEMPTS",
    "CancelCertainty",
    "CancelChildSummary",
    "CancelCleanup",
    "CancelDetachedSummary",
    "CancelEffect",
    "CancelLease",
    "CancelReason",
    "CancelReconciliation",
    "CancelWorkerAck",
    "CancellationNotice",
    "CancellationRecord",
    "CancellationResult",
    "CancellationState",
    "Cancellations",
    "CleanupEffect",
    "CleanupHook",
    "CleanupOutcome",
    "ReconcileOutcome",
]
