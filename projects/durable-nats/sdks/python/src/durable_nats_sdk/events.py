"""Typed operational events for worker observability.

Events carry bounded dimensions only. They never carry promise or task
identifiers, origin names, function names, or payloads. Observers are isolated
from the worker by a bounded queue and a dedicated daemon thread.
"""

from __future__ import annotations

import asyncio
import inspect
import queue
import threading
from collections import OrderedDict
from dataclasses import dataclass
from enum import StrEnum
from typing import ClassVar, Protocol, TypeAlias

DEFAULT_EVENT_QUEUE_CAPACITY = 1024
DEFAULT_EVENT_SHUTDOWN_TIMEOUT_SECS = 0.5
SUSPENSION_TRACKING_CAPACITY = 1024


class HandlerOutcome(StrEnum):
    """The terminal state of one admitted handler."""

    COMPLETED = "completed"
    FAILED = "failed"
    SUSPENDED = "suspended"
    RELEASED = "released"
    LOST_OWNERSHIP = "lost_ownership"
    ABANDONED = "abandoned"


class OwnershipLossReason(StrEnum):
    """Why a worker stopped owning a task."""

    FENCING_CONFLICT = "fencing_conflict"


class _Event:
    __slots__ = ()

    name: ClassVar[str]
    unit: ClassVar[str]

    def fields(self) -> tuple[tuple[str, str], ...]:
        raise NotImplementedError

    def render(self) -> str:
        parts = [f"event={self.name}", f"unit={self.unit}"]
        parts.extend(f"{name}={value}" for name, value in self.fields())
        return " ".join(parts)


@dataclass(frozen=True, slots=True)
class HandlerAdmitted(_Event):
    """A handler was admitted after its task acquire succeeded. Unit: count."""

    name: ClassVar[str] = "handler_admitted"
    unit: ClassVar[str] = "count"

    def fields(self) -> tuple[tuple[str, str], ...]:
        return ()


@dataclass(frozen=True, slots=True)
class HandlerFinished(_Event):
    """A handler ended. Unit: count."""

    outcome: HandlerOutcome

    name: ClassVar[str] = "handler_finished"
    unit: ClassVar[str] = "count"

    def fields(self) -> tuple[tuple[str, str], ...]:
        return (("outcome", self.outcome.value),)


@dataclass(frozen=True, slots=True)
class ReplayPerformed(_Event):
    """Recorded steps were answered from the journal. Unit: count."""

    replayed_steps: int
    matched: bool

    name: ClassVar[str] = "replay_performed"
    unit: ClassVar[str] = "count"

    def fields(self) -> tuple[tuple[str, str], ...]:
        return (
            ("replayed_steps", str(self.replayed_steps)),
            ("matched", "true" if self.matched else "false"),
        )


@dataclass(frozen=True, slots=True)
class WaitLatency(_Event):
    """Time from a suspension to the resume that continued it. Unit: ms."""

    wait_ms: int

    name: ClassVar[str] = "wait_latency"
    unit: ClassVar[str] = "ms"

    def fields(self) -> tuple[tuple[str, str], ...]:
        return (("wait_ms", str(self.wait_ms)),)


@dataclass(frozen=True, slots=True)
class OwnershipLost(_Event):
    """A heartbeat or task mutation observed a fencing conflict. Unit: count."""

    reason: OwnershipLossReason

    name: ClassVar[str] = "ownership_lost"
    unit: ClassVar[str] = "count"

    def fields(self) -> tuple[tuple[str, str], ...]:
        return (("reason", self.reason.value),)


OperationalEvent: TypeAlias = (
    HandlerAdmitted | HandlerFinished | ReplayPerformed | WaitLatency | OwnershipLost
)


class OperationalEventObserver(Protocol):
    """Receives operational events on the dispatcher's thread."""

    def __call__(self, event: OperationalEvent) -> object:
        ...


@dataclass(frozen=True, slots=True)
class OperationalEventStats:
    """Process-local counters for events the dispatcher could not deliver."""

    dropped: int = 0
    failed: int = 0


@dataclass(slots=True)
class ReplayTracker:
    """Mutable replay accounting for one handler execution."""

    replayed_steps: int = 0
    matched: bool = True


class SuspensionTracker:
    """Bounded process-local record of when this worker suspended a task."""

    def __init__(self, capacity: int = SUSPENSION_TRACKING_CAPACITY) -> None:
        if capacity < 1:
            raise ValueError("suspension tracking capacity must be positive")
        self._capacity = capacity
        self._entries: OrderedDict[str, tuple[int, float]] = OrderedDict()

    def __len__(self) -> int:
        return len(self._entries)

    def record(self, task_id: str, version: int, at: float) -> None:
        self._entries.pop(task_id, None)
        while len(self._entries) >= self._capacity:
            self._entries.popitem(last=False)
        self._entries[task_id] = (version, at)

    def take(self, task_id: str, version: int) -> float | None:
        entry = self._entries.pop(task_id, None)
        if entry is None or entry[0] != version:
            return None
        return entry[1]

    def clear(self) -> None:
        self._entries.clear()


_STOP = object()


class EventDispatcher:
    """Bounded, exception-isolating dispatcher for operational events.

    ``emit`` never waits for an observer. A full queue drops the event and
    increments the drop counter. Observer exceptions are caught on the
    dispatcher thread and increment the failure counter.
    """

    def __init__(
        self,
        observer: OperationalEventObserver,
        capacity: int = DEFAULT_EVENT_QUEUE_CAPACITY,
    ) -> None:
        if capacity < 1:
            raise ValueError("event queue capacity must be positive")
        self._observer = observer
        self._queue: queue.Queue[OperationalEvent | object] = queue.Queue(maxsize=capacity)
        self._lock = threading.Lock()
        self._dropped = 0
        self._failed = 0
        self._accepting = True
        self._closed = False
        self._loop: asyncio.AbstractEventLoop | None = None
        self._thread = threading.Thread(
            target=self._run,
            name="durable-nats-sdk-events",
            daemon=True,
        )
        self._thread.start()

    def emit(self, event: OperationalEvent) -> None:
        with self._lock:
            if not self._accepting:
                self._dropped += 1
                return
            try:
                self._queue.put_nowait(event)
            except queue.Full:
                self._dropped += 1

    def stats(self) -> OperationalEventStats:
        with self._lock:
            return OperationalEventStats(dropped=self._dropped, failed=self._failed)

    def close(self, timeout: float = DEFAULT_EVENT_SHUTDOWN_TIMEOUT_SECS) -> None:
        with self._lock:
            if self._closed:
                return
            self._closed = True
            self._accepting = False
            try:
                self._queue.put_nowait(_STOP)
            except queue.Full:
                try:
                    self._queue.get_nowait()
                except queue.Empty:
                    pass
                try:
                    self._queue.put_nowait(_STOP)
                except queue.Full:
                    pass
        self._thread.join(timeout)

    def _record_failure(self) -> None:
        with self._lock:
            self._failed += 1

    def _run(self) -> None:
        loop: asyncio.AbstractEventLoop | None = None
        try:
            while True:
                item = self._queue.get()
                if item is _STOP:
                    return
                try:
                    result = self._observer(item)
                    if inspect.isawaitable(result):
                        if loop is None:
                            loop = asyncio.new_event_loop()
                            self._loop = loop
                            asyncio.set_event_loop(loop)
                        loop.run_until_complete(result)
                except BaseException:
                    self._record_failure()
        finally:
            if loop is not None:
                loop.close()
