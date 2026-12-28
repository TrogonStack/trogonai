"""In-process local network backend.

`LocalNetwork` implements the `Network` ABC entirely in memory - no NATS
connection required. Useful for unit tests and local development.

State machine semantics mirror the server:
- Promises: pending -> resolved | rejected (monotonic; idempotent on same state)
- Tasks: pending -> acquired -> fulfilled | released | suspended
- 404 when the task itself is not found
- 409 when the task's backing promise is missing, already settled, or past
  its timeout, and on other conflicts (e.g., task already acquired by
  another pid)

Note on locking: all _handle_* methods are called with self._lock held.
They must not call any coroutine that also tries to acquire self._lock.
Side effects that need network I/O (pushing messages to subscribers) are
always scheduled via asyncio.create_task so they run after the lock is
released.
"""

from __future__ import annotations

import asyncio
import copy
import json
import logging
import re
import time
from abc import ABC, abstractmethod
from collections.abc import Callable
from enum import StrEnum
from typing import Any

from croniter import croniter
from pydantic import TypeAdapter, ValidationError

from durable_nats_sdk.compensation import (
    COMPENSATION_ACTION_ID_MAX_BYTES,
    COMPENSATION_CAPABILITY,
    COMPENSATION_GROUP_MAX_BYTES,
    COMPENSATION_MAX_ACTIONS,
    COMPENSATION_MAX_ORDER,
    COMPENSATION_RECORD_VERSION,
    COMPENSATION_TARGET_CHILD_ID_MAX_BYTES,
    compensation_child_id,
)
from durable_nats_sdk.errors import (
    ServerError,
    payload_too_large_from_state_reply,
)
from durable_nats_sdk.local_actors import LiveWaiter, LocalActors, is_protected, state_accepts
from durable_nats_sdk.network import Network, versioned_worker_subject
from durable_nats_sdk.wire import (
    ENGINE_INFO_CAPABILITY,
    ENGINE_INFO_SCOPE,
    FUNCTION_VERSION_TAG,
    MAX_WORKER_DECLARATION_PAIRS,
    OBJECT_COORDINATION_CAPABILITY,
    OBJECT_INVOKE_CAPABILITY,
    OBJECT_STATE_CAPABILITY,
    OBJECT_TURN_CAPABILITY,
    OBJECT_TURN_FIFO_CAPABILITY,
    RETRY_ACCOUNTING_CAPABILITY,
    TASK_VERSION_ADMISSION_CAPABILITY,
    TASK_VERSION_ROUTING_CAPABILITY,
    VERSION,
    ResponseEnvelope,
    ResponseHead,
    TaskRetryDecision,
    Value,
    WorkerDeclaration,
    validate_function_version,
)

logger = logging.getLogger(__name__)

TIMER_TAG = "workflow:timer"

_WORKER_DECLARATION_ADAPTER = TypeAdapter(WorkerDeclaration)

# The engine derives its state budget from the broker max_payload minus 256
# bytes of KV write overhead. The default broker budget is 1,048,576 bytes.
DEFAULT_PAYLOAD_LIMIT = 1_048_320
DEFAULT_MAX_PENDING_TIMERS = 1024
_WAITER_TTL_MS = 5000
_JOURNAL_LIMIT = 32
_JOURNAL_REPLY_BYTES = 128 * 1024


class LocalCapability(StrEnum):
    """Operation names the in-process backend can report as supported or missing."""

    ENGINE_INFO = "engine.info"
    OBJECT_INVOCATIONS = OBJECT_INVOKE_CAPABILITY
    OBJECT_COORDINATION = OBJECT_COORDINATION_CAPABILITY
    OBJECT_INVOKE = "object.invoke"
    OBJECT_STATE = OBJECT_STATE_CAPABILITY
    OBJECT_GET = "object.get"
    OBJECT_COMMIT = "object.commit"
    OBJECT_TURNS = OBJECT_TURN_CAPABILITY
    OBJECT_TURN_FIFO = OBJECT_TURN_FIFO_CAPABILITY
    OBJECT_TURN = "object.turn"
    OBJECT_TURN_COMMIT = "object.turn.commit"
    COMPENSATION = "run.compensation.v1"
    COMPENSATION_BEGIN = "compensation.begin"
    COMPENSATION_ACTION_REPORT = "compensation.action_report"
    COMPENSATION_INTERVENTION_OPEN = "compensation.intervention_open"
    COMPENSATION_RESOLVE = "compensation.resolve"
    COMPENSATION_GET = "compensation.get"
    PROMISE_SETTLEMENT_SEQUENCE = "promise.settlement_sequence.v1"
    TASK_ATTEMPT = "task.attempt.v1"
    TASK_RETRY_ACCOUNTING = "task.retry_accounting.v1"
    TASK_VERSION_ADMISSION = "task.version_admission.v1"
    TASK_VERSION_ROUTING = "task.version_routing.v1"
    PROMISE_GET = "promise.get"
    PROMISE_SEARCH = "promise.search"
    PROMISE_CREATE = "promise.create"
    PROMISE_SETTLE = "promise.settle"
    PROMISE_REGISTER_LISTENER = "promise.register_listener"
    PROMISE_REGISTER_CALLBACK = "promise.register_callback"
    PROMISE_TIMEOUT = "promise.timeout"
    TASK_GET = "task.get"
    TASK_SEARCH = "task.search"
    TASK_CREATE = "task.create"
    TASK_ACQUIRE = "task.acquire"
    TASK_RELEASE = "task.release"
    TASK_SUSPEND = "task.suspend"
    TASK_FULFILL = "task.fulfill"
    TASK_FENCE = "task.fence"
    TASK_HALT = "task.halt"
    TASK_CONTINUE = "task.continue"
    WORKER_ANNOUNCE = "worker.announce"
    TASK_HEARTBEAT = "task.heartbeat"
    TASK_TIMEOUT = "task.timeout"
    RUN_INSPECT = "run.inspect"
    SCHEDULE_CREATE = "schedule.create"
    SCHEDULE_GET = "schedule.get"
    SCHEDULE_DELETE = "schedule.delete"
    SCHEDULE_SEARCH = "schedule.search"
    SCHEDULE_TIMEOUT = "schedule.timeout"
    DEBUG_START = "debug.start"
    DEBUG_STOP = "debug.stop"
    DEBUG_RESET = "debug.reset"
    DEBUG_TICK = "debug.tick"
    DEBUG_SNAP = "debug.snap"
    SIGNAL_SEND = "signal.send"
    SIGNAL_RECEIVE = "signal.receive"
    SIGNAL_BIND = "signal.bind"
    SIGNAL_RECEIPT = "signal.receipt"
    SIGNAL_CLOSE = "signal.close"


LOCAL_SUPPORTED_CAPABILITIES = frozenset(
    {
        LocalCapability.ENGINE_INFO,
        LocalCapability.OBJECT_INVOKE,
        LocalCapability.OBJECT_INVOCATIONS,
        LocalCapability.OBJECT_COORDINATION,
        LocalCapability.OBJECT_STATE,
        LocalCapability.OBJECT_GET,
        LocalCapability.OBJECT_COMMIT,
        LocalCapability.OBJECT_TURNS,
        LocalCapability.OBJECT_TURN_FIFO,
        LocalCapability.OBJECT_TURN,
        LocalCapability.OBJECT_TURN_COMMIT,
        LocalCapability.COMPENSATION,
        LocalCapability.COMPENSATION_BEGIN,
        LocalCapability.COMPENSATION_ACTION_REPORT,
        LocalCapability.COMPENSATION_INTERVENTION_OPEN,
        LocalCapability.COMPENSATION_RESOLVE,
        LocalCapability.COMPENSATION_GET,
        LocalCapability.RUN_INSPECT,
        LocalCapability.PROMISE_SETTLEMENT_SEQUENCE,
        LocalCapability.TASK_ATTEMPT,
        LocalCapability.TASK_RETRY_ACCOUNTING,
        LocalCapability.TASK_VERSION_ADMISSION,
        LocalCapability.TASK_VERSION_ROUTING,
        LocalCapability.PROMISE_GET,
        LocalCapability.PROMISE_SEARCH,
        LocalCapability.PROMISE_CREATE,
        LocalCapability.PROMISE_SETTLE,
        LocalCapability.PROMISE_REGISTER_LISTENER,
        LocalCapability.PROMISE_REGISTER_CALLBACK,
        LocalCapability.TASK_GET,
        LocalCapability.TASK_CREATE,
        LocalCapability.TASK_ACQUIRE,
        LocalCapability.TASK_RELEASE,
        LocalCapability.TASK_SUSPEND,
        LocalCapability.TASK_FULFILL,
        LocalCapability.TASK_HEARTBEAT,
        LocalCapability.WORKER_ANNOUNCE,
        LocalCapability.SCHEDULE_CREATE,
        LocalCapability.SCHEDULE_GET,
        LocalCapability.SCHEDULE_DELETE,
    }
)
LOCAL_UNSUPPORTED_CAPABILITIES = (
    frozenset(LocalCapability) - LOCAL_SUPPORTED_CAPABILITIES
)

_READ_ONLY_KINDS = frozenset(
    {
        "engine.info",
        "object.get",
        "compensation.get",
        "promise.get",
        "promise.search",
        "run.inspect",
        "task.get",
        "schedule.get",
    }
)


class LocalClock(ABC):
    """Clock used by the local backend for timestamps and durable timers."""

    @abstractmethod
    def now_ms(self) -> int:
        """Return the current Unix time in milliseconds."""

    @abstractmethod
    async def sleep_until_ms(self, until_ms: int) -> None:
        """Wait until the clock reaches ``until_ms``."""


class SystemClock(LocalClock):
    """Real wall clock backed by ``asyncio.sleep``."""

    def now_ms(self) -> int:
        return int(time.time() * 1000)

    async def sleep_until_ms(self, until_ms: int) -> None:
        while True:
            remaining_ms = until_ms - self.now_ms()
            if remaining_ms <= 0:
                return
            await asyncio.sleep(remaining_ms / 1000)


class ManualClock(LocalClock):
    """Caller-controlled clock; timers fire only when the clock advances."""

    def __init__(self, start_ms: int = 0) -> None:
        self._now_ms = int(start_ms)
        self._event = asyncio.Event()

    def now_ms(self) -> int:
        return self._now_ms

    def advance_to_ms(self, new_ms: int) -> None:
        self._now_ms = int(new_ms)
        self._event.set()

    def advance_by_ms(self, delta_ms: int) -> None:
        if delta_ms < 0:
            raise ValueError("clock cannot move backwards")
        self.advance_to_ms(self._now_ms + int(delta_ms))

    async def sleep_until_ms(self, until_ms: int) -> None:
        while self._now_ms < until_ms:
            self._event.clear()
            if self._now_ms >= until_ms:
                return
            await self._event.wait()


class UnsupportedLocalOperationError(ServerError):
    """The local backend does not implement an operation.

    ``capability`` is the missing operation flag, or ``None`` when the
    operation name is not part of the known protocol surface.
    """

    def __init__(self, operation: str) -> None:
        self.operation = operation
        try:
            capability = LocalCapability(operation)
        except ValueError:
            capability = None
        self.capability = capability
        self.flag = capability
        super().__init__(
            400,
            operation,
            {
                "error": f"unsupported operation: {operation}",
                "capability": operation,
            },
        )


def _make_response(kind: str, corr_id: str, status: int, data: Any) -> ResponseEnvelope:
    return ResponseEnvelope(
        kind=kind,
        head=ResponseHead(corrId=corr_id, status=status, version=VERSION),
        data=data,
    )


def _error(kind: str, corr_id: str, status: int, message: str) -> ResponseEnvelope:
    return _make_response(kind, corr_id, status, {"error": message})


class _FakeMsg:
    def __init__(self, data: bytes) -> None:
        self.data = data


_CLOSE = object()


class _LocalSub:
    """Minimal subscription that forwards messages pushed by LocalNetwork."""

    def __init__(self) -> None:
        self._queue: asyncio.Queue[Any] = asyncio.Queue()
        self.__closed = False
        self._owner: LocalNetwork | None = None
        self._subject: str | None = None

    # The iterator blocks on the queue instead of polling on a timer, so a
    # close must wake it. Callers and tests that assign ``_closed = True``
    # directly go through this setter and still enqueue the wake-up.
    @property
    def _closed(self) -> bool:
        return self.__closed

    @_closed.setter
    def _closed(self, value: bool) -> None:
        if value == self.__closed:
            return
        self.__closed = value
        if value:
            self._queue.put_nowait(_CLOSE)

    def _attach(self, owner: LocalNetwork, subject: str) -> None:
        self._owner = owner
        self._subject = subject

    def _close(self) -> None:
        self._closed = True

    async def push(self, data: bytes) -> None:
        if not self._closed:
            await self._queue.put(data)

    @property
    def messages(self):
        return self._message_iter()

    async def _message_iter(self):
        while True:
            item = await self._queue.get()
            if item is _CLOSE:
                return
            if self._closed:
                continue
            yield _FakeMsg(item)

    async def unsubscribe(self) -> None:
        self._close()
        owner = self._owner
        subject = self._subject
        if owner is None or subject is None:
            return
        async with owner._lock:
            subs = owner._subs.get(subject)
            if not subs:
                return
            try:
                subs.remove(self)
            except ValueError:
                return
            if not subs:
                owner._subs.pop(subject, None)


class LocalNetwork(Network):
    """In-process network backend implementing the server state machine.

    All state lives in plain Python dicts guarded by a single asyncio.Lock.
    Subscriptions receive messages via asyncio queues.

    ``capabilities`` reports the operation flags this backend implements.
    An operation outside that set is rejected with
    :class:`UnsupportedLocalOperationError`; it never appears to succeed.
    """

    capabilities = LOCAL_SUPPORTED_CAPABILITIES
    unsupported_capabilities = LOCAL_UNSUPPORTED_CAPABILITIES

    def __init__(
        self,
        *,
        clock: LocalClock | None = None,
        payload_limit: int | None = DEFAULT_PAYLOAD_LIMIT,
        max_pending_timers: int = DEFAULT_MAX_PENDING_TIMERS,
        retry_accounting: bool = False,
    ) -> None:
        if payload_limit is not None:
            if (
                isinstance(payload_limit, bool)
                or not isinstance(payload_limit, int)
                or payload_limit < 1
            ):
                raise ValueError("payload_limit must be positive or None")
        if (
            isinstance(max_pending_timers, bool)
            or not isinstance(max_pending_timers, int)
            or max_pending_timers < 1
        ):
            raise ValueError("max_pending_timers must be positive")
        self._lock = asyncio.Lock()
        self._promises: dict[str, dict[str, Any]] = {}
        self._tasks: dict[str, dict[str, Any]] = {}
        self._schedules: dict[str, dict[str, Any]] = {}
        self._objects: dict[str, dict[str, dict[str, Any]]] = {}
        self._object_turns: dict[tuple[str, str], dict[str, Any]] = {}
        # Dict insertion order is FIFO. Refreshing an expiry preserves position.
        self._object_waiters: dict[tuple[str, str], dict[str, LiveWaiter]] = {}
        self._actors = LocalActors()
        self._last_turn_token = 0
        self._compensations: dict[str, dict[str, Any]] = {}
        # subject -> list[_LocalSub]
        self._subs: dict[str, list[_LocalSub]] = {}
        # promise_id -> list of listener addresses (NATS subjects)
        self._listeners: dict[str, list[str]] = {}
        # promise_id -> list of awaiter task IDs (for task.suspend callbacks)
        self._callbacks: dict[str, list[str]] = {}
        self._closed = False
        self._connection_listeners: list[Any] = []
        self._clock = clock if clock is not None else SystemClock()
        self._payload_limit = payload_limit
        self._max_pending_timers = max_pending_timers
        self._retry_accounting = retry_accounting
        self.capabilities = (
            LOCAL_SUPPORTED_CAPABILITIES
            if retry_accounting
            else LOCAL_SUPPORTED_CAPABILITIES - {LocalCapability.TASK_RETRY_ACCOUNTING}
        )
        self._timer_tasks: dict[str, asyncio.Task[None]] = {}
        self._retry_timers: dict[str, asyncio.Task[None]] = {}
        self._pending_effects: list[Callable[[], None]] | None = None
        self._state_event = asyncio.Event()
        self._last_settlement_seq = 0

    @property
    def clock(self) -> LocalClock:
        return self._clock

    @property
    def payload_limit(self) -> int | None:
        return self._payload_limit

    @property
    def retry_accounting(self) -> bool:
        """Whether this backend emulates the run-wide retry envelope."""
        return self._retry_accounting

    def supports(self, operation: str | LocalCapability) -> bool:
        """Whether ``operation`` has a local implementation."""
        try:
            capability = LocalCapability(operation)
        except ValueError:
            return False
        return capability in self.capabilities

    def missing_capability(
        self, operation: str | LocalCapability
    ) -> LocalCapability | None:
        """Return the unsupported flag for ``operation``, if it is known."""
        try:
            capability = LocalCapability(operation)
        except ValueError:
            return None
        if capability in self.capabilities:
            return None
        return capability

    # ------------------------------------------------------------------
    # Network ABC
    # ------------------------------------------------------------------

    async def send(self, envelope: Any) -> ResponseEnvelope:
        kind = envelope.kind
        corr_id = envelope.head.corr_id or ""
        data = envelope.data
        mutating = kind not in _READ_ONLY_KINDS

        async with self._lock:
            handler = self._dispatch.get(kind)
            if handler is None:
                raise UnsupportedLocalOperationError(kind)

            snapshot = None
            if mutating:
                snapshot = self._snapshot()
            committed_effects: list[Callable[[], None]] = []
            restored = False
            self._pending_effects = []
            try:
                now = self._clock.now_ms()
                self._expire_due_promises_nolock(now)
                self._expire_due_leases_nolock(now)
                committed_effects = self._pending_effects
                self._pending_effects = []
                resp = await handler(self, corr_id, data)
                if snapshot is not None:
                    if resp.head.status < 400:
                        size = self._state_size()
                        limit = self._payload_limit
                        if limit is not None:
                            if size > limit:
                                self._restore(snapshot)
                                restored = True
                                resp = _make_response(
                                    kind,
                                    corr_id,
                                    400,
                                    f"resulting state of {size} bytes exceeds the "
                                    f"{limit} byte payload limit",
                                )
            except Exception:
                if snapshot is not None:
                    self._restore(snapshot)
                raise
            finally:
                effects = self._pending_effects or []
                self._pending_effects = None

        if resp.head.status >= 400:
            if not restored:
                for effect in committed_effects:
                    effect()
            too_large = payload_too_large_from_state_reply(
                kind, resp.head.status, resp.data
            )
            if too_large is not None:
                raise too_large
            raise ServerError(resp.head.status, resp.kind, resp.data)
        for effect in [*committed_effects, *effects]:
            effect()
        return resp

    async def subscribe(
        self, subject: str, queue_group: str | None = None
    ) -> _LocalSub:
        sub = _LocalSub()
        sub._attach(self, subject)
        async with self._lock:
            self._subs.setdefault(subject, []).append(sub)
        return sub

    @property
    def delivery_state(self) -> str:
        return "closed" if self._closed else "connected"

    def add_connection_listener(self, callback: Any) -> None:
        self._connection_listeners.append(callback)

    def _remove_connection_listener(self, callback: Any) -> None:
        try:
            self._connection_listeners.remove(callback)
        except ValueError:
            pass

    async def close(self) -> None:
        async with self._lock:
            for subs in self._subs.values():
                for sub in subs:
                    sub._close()
            self._subs.clear()
            self._listeners.clear()
            self._callbacks.clear()
            self._compensations.clear()
            self._objects.clear()
            self._object_turns.clear()
            self._object_waiters.clear()
            self._actors = LocalActors()
            timer_tasks = list(self._timer_tasks.values())
            self._timer_tasks.clear()
            retry_timer_tasks = list(self._retry_timers.values())
            self._retry_timers.clear()
            already_closed = self._closed
            self._closed = True
            self._state_event.set()
        for task in timer_tasks:
            task.cancel()
        for task in retry_timer_tasks:
            task.cancel()
        await asyncio.gather(*timer_tasks, *retry_timer_tasks, return_exceptions=True)
        if not already_closed:
            for callback in tuple(self._connection_listeners):
                try:
                    callback("closed")
                except Exception:
                    logger.debug("connection listener failed", exc_info=True)
        self._connection_listeners.clear()

    async def wait_for_promise(self, promise_id: str, delay: float = 0.0) -> None:
        """Wait until ``promise_id`` leaves the pending state.

        Waiters share one state event, so no waiter list grows with traffic.
        The event only wakes the loop; the promise state is authoritative.
        """
        while True:
            async with self._lock:
                if self._closed:
                    raise ConnectionError("local network closed")
                self._expire_due_promises_nolock(self._clock.now_ms())
                promise = self._promises.get(promise_id)
                if promise is None or promise["state"] != "pending":
                    return
            self._state_event.clear()
            async with self._lock:
                if self._closed:
                    raise ConnectionError("local network closed")
                self._expire_due_promises_nolock(self._clock.now_ms())
                promise = self._promises.get(promise_id)
                if promise is None or promise["state"] != "pending":
                    return
            await self._state_event.wait()

    # ------------------------------------------------------------------
    # Internal helpers (all called with self._lock held)
    # ------------------------------------------------------------------

    def _defer(self, effect: Callable[[], None]) -> None:
        """Run ``effect`` after the current request commits, or now."""
        if self._pending_effects is None:
            effect()
        else:
            self._pending_effects.append(effect)

    def _snapshot(self) -> tuple[Any, ...]:
        return (
            copy.deepcopy(self._promises),
            copy.deepcopy(self._tasks),
            copy.deepcopy(self._schedules),
            copy.deepcopy(self._objects),
            self._object_turns.copy(),
            copy.deepcopy(self._object_waiters),
            copy.deepcopy(self._actors),
            self._last_turn_token,
            copy.deepcopy(self._listeners),
            copy.deepcopy(self._callbacks),
            copy.deepcopy(self._compensations),
            self._last_settlement_seq,
        )

    def _restore(self, snapshot: tuple[Any, ...]) -> None:
        (
            promises,
            tasks,
            schedules,
            objects,
            object_turns,
            object_waiters,
            actors,
            last_turn_token,
            listeners,
            callbacks,
            compensations,
            last_settlement_seq,
        ) = snapshot
        self._promises = promises
        self._tasks = tasks
        self._schedules = schedules
        self._objects = objects
        self._object_turns = object_turns
        self._object_waiters = object_waiters
        self._actors = actors
        self._last_turn_token = last_turn_token
        self._listeners = listeners
        self._callbacks = callbacks
        self._compensations = compensations
        self._last_settlement_seq = last_settlement_seq

    def _state_size(self) -> int:
        state = {
            "promises": self._promises,
            "tasks": self._tasks,
            "schedules": self._schedules,
            "listeners": self._listeners,
            "callbacks": self._callbacks,
            "compensations": self._compensations,
            "lastSettlementSeq": self._last_settlement_seq,
        }
        if self._objects:
            state["objects"] = self._objects
        if self._actors.records:
            state["actorInboxes"] = {
                "records": list(self._actors.records.items()),
                "pending": list(self._actors.pending.items()),
                "messages": self._actors.messages,
            }
        if self._last_turn_token or self._object_waiters:
            state["objectTurns"] = {
                "lastToken": self._last_turn_token,
                "leases": list(self._object_turns.items()),
                "waiters": list(self._object_waiters.items()),
            }
        encoded = json.dumps(
            state, separators=(",", ":"), sort_keys=True, default=str
        ).encode("utf-8")
        return len(encoded)

    def _notify_state_changed(self) -> None:
        self._state_event.set()

    def _assign_settlement_seq_nolock(self, promise: dict[str, Any]) -> None:
        if promise["state"] == "pending":
            return
        if promise.get("settlementSeq") is not None:
            return
        self._last_settlement_seq += 1
        promise["settlementSeq"] = self._last_settlement_seq

    def _expire_due_promises_nolock(self, now: int) -> None:
        due = [
            promise
            for promise in self._promises.values()
            if promise["state"] == "pending" and promise.get("timeoutAt", 0) <= now
        ]
        due.sort(key=lambda promise: (promise.get("timeoutAt", 0), promise["id"]))
        for promise in due:
            current = self._promises.get(promise["id"])
            if (
                current is None
                or current["state"] != "pending"
                or current.get("timeoutAt", 0) > now
            ):
                continue
            state = (
                "resolved"
                if current.get("tags", {}).get(TIMER_TAG) == "true"
                else "rejected_timedout"
            )
            if self._settle_promise_nolock(
                current["id"],
                state,
                {},
                settled_at_ms=current.get("timeoutAt", 0),
            ):
                self._interrupt_compensation_for_timeout(
                    current["id"], current.get("timeoutAt", 0), now
                )
                self._schedule_unblock(current["id"])

    def _interrupt_compensation_for_timeout(
        self, run_id: str, timeout_at: int, now: int
    ) -> None:
        record = self._compensations.get(run_id)
        if record is None:
            return
        if record.get("version") != COMPENSATION_RECORD_VERSION:
            return
        if record.get("outcome") is not None:
            return
        actions = record.get("actions") or []
        for action in actions:
            state = action.get("state")
            if state in ("completed", "failed", "unknown"):
                continue
            if state == "in_progress":
                action["state"] = "unknown"
                action["outcome"] = "unknown"
                action["started"] = True
            else:
                action["state"] = "not_started"
                action["outcome"] = None
        blocking = next(
            (
                action
                for action in actions
                if action.get("state") in ("unknown", "not_started")
            ),
            None,
        )
        if blocking is not None:
            record["blockingActionId"] = blocking.get("actionId")
        record["phase"] = "interrupted"
        record["outcome"] = "interrupted"
        record["terminalAt"] = timeout_at
        record["updatedAt"] = now
        root = self._promises.get(run_id)
        if root is not None:
            record["rootState"] = root["state"]
            record["settledAt"] = root.get("settledAt")

    def _expire_due_leases_nolock(self, now: int) -> None:
        for task in self._tasks.values():
            if task.get("state") != "acquired":
                continue
            deadline = task.get("lease_expires_at")
            if deadline is None or deadline > now:
                continue
            task["state"] = "pending"
            task["ttl"] = None
            task["pid"] = None
            task["lease_expires_at"] = None
            task["attempt_ended"] = True

    def _begin_attempt_nolock(self, task: dict[str, Any]) -> None:
        current = task.get("attempt")
        if current is None:
            task["attempt"] = 1
        elif isinstance(current, int) and not isinstance(current, bool):
            if task.get("attempt_ended"):
                task["attempt"] = current + 1
        else:
            task["attempt"] = 1
        task["attempt_ended"] = False

    def _start_timer_task(self, promise_id: str, due_ms: int) -> None:
        if self._closed or promise_id in self._timer_tasks:
            return
        self._timer_tasks[promise_id] = asyncio.create_task(
            self._run_timer(promise_id, due_ms)
        )

    def _cancel_timer(self, promise_id: str) -> None:
        task = self._timer_tasks.pop(promise_id, None)
        if task is None:
            return
        if task is asyncio.current_task():
            return
        task.cancel()

    def _request_timer_cancel(self, promise_id: str) -> None:
        self._defer(lambda: self._cancel_timer(promise_id))

    async def _run_timer(self, promise_id: str, due_ms: int) -> None:
        try:
            await self._clock.sleep_until_ms(due_ms)
            async with self._lock:
                self._expire_due_promises_nolock(self._clock.now_ms())
                self._notify_state_changed()
        except asyncio.CancelledError:
            raise
        except Exception:
            logger.exception("local timer failed for %s", promise_id)
        finally:
            self._timer_tasks.pop(promise_id, None)

    def _promise_raw(self, promise_id: str) -> dict[str, Any] | None:
        return self._promises.get(promise_id)

    def _backing_promise_ok(self, task_id: str) -> bool:
        """True if task_id's own backing promise exists, is pending, and unexpired."""
        p = self._promise_raw(task_id)
        if p is None:
            return False
        if p["state"] != "pending":
            return False
        return p.get("timeoutAt", 0) > self._clock.now_ms()

    @staticmethod
    def _is_external(p: dict[str, Any]) -> bool:
        """Mirror the server's `is_external`: has a target, is a timer, is
        explicitly tagged external, or is tagged workflow:scope == "global"."""
        tags = p.get("tags", {})
        if not isinstance(tags, dict):
            return False
        if tags.get("workflow:target", ""):
            return True
        if tags.get("workflow:timer", "") == "true":
            return True
        if tags.get("workflow:external", "") == "true":
            return True
        return tags.get("workflow:scope", "") == "global"

    @staticmethod
    def _tags_timer_targeted(tags: dict[str, Any]) -> bool:
        """Mirror the server's `tags_timer_targeted` (protocol.rs): true when
        tags carry both workflow:timer == "true" and a non-empty
        workflow:target. A timer is never targeted; rejected at creation in
        promise.create, task.create, and schedule.create."""
        if not isinstance(tags, dict):
            return False
        is_timer = tags.get("workflow:timer", "") == "true"
        has_target = bool(tags.get("workflow:target", ""))
        return is_timer and has_target

    def _promise_to_wire(self, p: dict[str, Any]) -> dict[str, Any]:
        return dict(p)

    @staticmethod
    def _task_to_wire(task: dict[str, Any]) -> dict[str, Any]:
        wire = {
            key: task[key]
            for key in ("id", "state", "version", "resumes")
            if key in task
        }
        for key in ("ttl", "pid", "attempt"):
            if key in task and task[key] is not None:
                wire[key] = task[key]
        for wire_key, task_key in (
            ("attemptCount", "attempt_count"),
            ("policyId", "policy_id"),
            ("failureClass", "failure_class"),
            ("nextRetryAt", "next_retry_at"),
        ):
            if task.get(task_key) is not None:
                wire[wire_key] = task[task_key]
        if task.get("parked") is not None:
            wire["parked"] = task["parked"]
        return wire

    def _cancel_retry_timer(self, task_id: str) -> None:
        timer = self._retry_timers.pop(task_id, None)
        if timer is None or timer is asyncio.current_task():
            return
        timer.cancel()

    @staticmethod
    def _function_version_tag(tags: dict[str, Any]) -> str | None:
        raw = tags.get(FUNCTION_VERSION_TAG)
        if raw is None:
            return None
        try:
            return validate_function_version(raw)
        except (TypeError, ValueError):
            return None

    def _execute_subject_nolock(
        self, task: dict[str, Any], tags: dict[str, Any], target: str, now: int
    ) -> str:
        subject = target.removeprefix("nats://")
        version = self._function_version_tag(tags)
        if version is None:
            task.pop("parked", None)
            return subject
        function = tags.get("workflow:fn", "")
        if function:
            subject = f"{subject}.{version}"
        previous = task.get("parked")
        count = (
            int(previous.get("dispatchCount", 0)) + 1
            if isinstance(previous, dict)
            else 1
        )
        task["parked"] = {
            "reason": "version_unavailable",
            "function": function,
            "version": version,
            "subject": f"nats://{subject}",
            "dispatchCount": count,
            "lastDispatchAt": now,
        }
        return subject

    def _schedule_retry_offer(self, task: dict[str, Any], now: int) -> None:
        """Offer a released task now, or when its retained retry is due.

        At most one timer exists per task; a newer release replaces it.
        """
        task_id = task["id"]
        self._cancel_retry_timer(task_id)
        next_retry_at = task.get("next_retry_at")
        if next_retry_at is None or next_retry_at <= now:
            self._defer(
                lambda task_id=task_id: asyncio.create_task(
                    self._resume_task_async(task_id)
                )
            )
            return
        if self._closed:
            return
        self._retry_timers[task_id] = asyncio.create_task(
            self._run_retry_timer(task_id, next_retry_at)
        )

    async def _run_retry_timer(self, task_id: str, due_ms: int) -> None:
        try:
            await self._clock.sleep_until_ms(due_ms)
            async with self._lock:
                task = self._tasks.get(task_id)
                if (
                    task is None
                    or task.get("state") != "pending"
                    or task.get("next_retry_at") != due_ms
                ):
                    return
            await self._resume_task_async(task_id)
        except asyncio.CancelledError:
            raise
        except Exception:
            logger.exception("local retry timer failed for %s", task_id)
        finally:
            current = self._retry_timers.get(task_id)
            if current is asyncio.current_task():
                self._retry_timers.pop(task_id, None)

    def _settle_promise_nolock(
        self,
        promise_id: str,
        state: str,
        value: dict[str, Any],
        *,
        settled_at_ms: int | None = None,
    ) -> bool:
        """Settle a promise in-place. Returns True if state changed."""
        p = self._promises.get(promise_id)
        if p is None:
            return False
        if p["state"] != "pending":
            return p["state"] == state
        p["state"] = state
        p["value"] = value
        p["settledAt"] = (
            self._clock.now_ms() if settled_at_ms is None else settled_at_ms
        )
        self._assign_settlement_seq_nolock(p)
        self._request_timer_cancel(promise_id)
        self._notify_state_changed()
        return True

    def _schedule_push(self, subject: str, raw: bytes) -> None:
        """Schedule a push to subject's subscribers (runs outside the lock)."""
        subs = list(self._subs.get(subject, []))

        async def _do() -> None:
            for sub in subs:
                await sub.push(raw)

        self._defer(lambda: asyncio.create_task(_do()))

    def _schedule_unblock(self, promise_id: str) -> None:
        """Notify all listeners and resolve pending callbacks for promise_id."""
        p = self._promises.get(promise_id)
        if p is None:
            return

        # Fulfill the same-id task unconditionally, regardless of whether the
        # promise carries a workflow:target. Dispatching an execute message is
        # a separate, target-gated concern handled in _resume_task_async.
        same_id_task = self._tasks.get(promise_id)
        if same_id_task is not None and same_id_task["state"] != "fulfilled":
            same_id_task["state"] = "fulfilled"
            same_id_task["pid"] = None
            same_id_task["ttl"] = None
            same_id_task["lease_expires_at"] = None
            self._cancel_retry_timer(promise_id)

        wire = self._promise_to_wire(p)
        msg = json.dumps(
            {"kind": "unblock", "head": {"serverUrl": ""}, "data": {"promise": wire}}
        ).encode()

        # Notify push-based listeners (register_listener)
        for addr in self._listeners.pop(promise_id, []):
            self._schedule_push(addr, msg)

        # Notify callback-based awaiters (task.suspend callbacks)
        for awaiter_id in self._callbacks.pop(promise_id, []):
            self._defer(
                lambda awaiter_id=awaiter_id: asyncio.create_task(
                    self._resume_task_async(awaiter_id)
                )
            )
        self._notify_state_changed()

    async def _resume_task_async(self, task_id: str) -> None:
        """Send execute message to the task's target address (runs outside lock).

        Dispatch is gated on workflow:target being present, but this gate
        only decides whether an execute message is pushed - it never governs
        whether the task itself gets fulfilled on settlement (see
        _schedule_unblock).
        """
        async with self._lock:
            t = self._tasks.get(task_id)
            p = self._promise_raw(task_id)
            if t is None or p is None:
                return

            addr = p.get("tags", {}).get("workflow:target", "")
            if not addr:
                return

            if t["state"] == "suspended":
                t["state"] = "pending"
                t["pid"] = None
                t["ttl"] = None
                t["lease_expires_at"] = None
                t["attempt_ended"] = False
            next_retry_at = t.get("next_retry_at")
            if next_retry_at is not None and next_retry_at > self._clock.now_ms():
                return
            version = t.get("version", 0)
            subject = self._execute_subject_nolock(
                t, p.get("tags", {}), addr, self._clock.now_ms()
            )

        raw = json.dumps(
            {
                "kind": "execute",
                "head": {"serverUrl": ""},
                "data": {"task": {"id": task_id, "version": version}},
            }
        ).encode()
        self._schedule_push(subject, raw)

    # ------------------------------------------------------------------
    # Request handlers (called with self._lock held)
    # ------------------------------------------------------------------

    def _object_record(self, data: dict[str, Any]) -> dict[str, Any]:
        for field in ("name", "key", "commandId"):
            value = data.get(field)
            if field == "commandId" and value is None:
                continue
            if not isinstance(value, str) or not value or "\0" in value:
                raise ValueError("invalid object identity")
        return self._objects.get(data["name"], {}).get(data["key"], {})

    async def _handle_object_get(
        self, corr_id: str, data: dict[str, Any]
    ) -> ResponseEnvelope:
        try:
            current = self._object_record(data)
        except ValueError as exc:
            return _error("object.get", corr_id, 400, str(exc))
        address = (data["name"], data["key"])
        if not state_accepts(current, self._actors.pending_head(address), False):
            return _make_response("object.get", corr_id, 409, {"code": "state_protection_conflict"})
        snapshot = {"version": current.get("version", 0)}
        if current:
            snapshot["state"] = copy.deepcopy(current["state"])
            receipt = current["receipts"].get(data.get("commandId"))
            if receipt:
                snapshot["receipt"] = copy.deepcopy(receipt)
        return _make_response("object.get", corr_id, 200, snapshot)

    def _expire_object_turns(self, now: int) -> None:
        self._object_turns = {
            k: v for k, v in self._object_turns.items() if v["expiresAt"] > now
        }
        for address, queue in list(self._object_waiters.items()):
            for waiter, entry in list(queue.items()):
                if entry.expires_at <= now:
                    del queue[waiter]
            if not queue:
                del self._object_waiters[address]

    async def _handle_object_invoke(
        self, corr_id: str, data: dict[str, Any]
    ) -> ResponseEnvelope:
        now = self._clock.now_ms()
        self._expire_object_turns(now)

        def can_admit(target: tuple[str, str], protected: bool) -> bool:
            if protected and (target in self._object_turns or target in self._object_waiters):
                return False
            current = self._objects.get(target[0], {}).get(target[1], {})
            return state_accepts(current, self._actors.head(target, now), protected)

        self._actors.dispatch_messages(now, can_admit)
        status, payload = self._actors.handle(
            data, now, self._objects, self._object_turns, self._object_waiters, can_admit
        )
        self._actors.dispatch_messages(now, can_admit)
        return _make_response("object.invoke", corr_id, status, payload)

    async def _handle_object_turn(
        self, corr_id: str, data: dict[str, Any]
    ) -> ResponseEnvelope:
        kind = "object.turn"
        try:
            current = self._object_record(data)
        except ValueError as exc:
            return _error(kind, corr_id, 400, str(exc))
        action = data.get("action")
        token = data.get("turnToken")
        waiter = data.get("waiterId")
        lease = data.get("leaseMs")
        if (
            action not in ("acquire", "enqueue", "poll", "withdraw", "renew", "release")
            or (action in ("renew", "release")) != (token is not None)
            or (action in ("enqueue", "poll", "withdraw")) != (waiter is not None)
            or (action in ("release", "withdraw")) != (lease is None)
            or (
                token is not None
                and (not isinstance(token, str) or not token or "\0" in token)
            )
            or (
                waiter is not None
                and (
                    not isinstance(waiter, str)
                    or not 1 <= len(waiter) <= 128
                    or "\0" in waiter
                )
            )
            or (
                lease is not None
                and (type(lease) is not int or not 1000 <= lease <= 300_000)
            )
        ):
            return _error(kind, corr_id, 400, "invalid object turn")
        now = self._clock.now_ms()
        address = (data["name"], data["key"])
        head = self._actors.head(address, now)
        if action not in ("release", "withdraw") and not state_accepts(current, head, False):
            return _make_response(kind, corr_id, 409, {"code": "state_protection_conflict"})
        self._expire_object_turns(now)
        turn = self._object_turns.get(address)
        queue = self._object_waiters.get(address, {})
        if action == "withdraw":
            removed = queue.pop(waiter, None) is not None
            if not queue:
                self._object_waiters.pop(address, None)
            return _make_response(kind, corr_id, 200, {"granted": removed})
        if action in ("renew", "release"):
            if turn is None or turn["token"] != token:
                return _make_response(kind, corr_id, 200, {"granted": False})
            if action == "release":
                del self._object_turns[address]
                return _make_response(kind, corr_id, 200, {"granted": True})
            waiter = turn["waiterId"]
        elif waiter is not None and turn is not None and turn["waiterId"] == waiter:
            token = turn["token"]
        else:
            if action == "poll" and waiter not in queue:
                return _make_response(kind, corr_id, 200, {"granted": False})
            entry = queue.get(waiter)
            after = (
                entry.after_sequence if entry else len(self._actors.records.get(address, {}))
            )
            if (
                turn is not None
                or (queue and next(iter(queue)) != waiter)
                or (head is not None and head["sequence"] <= after)
            ):
                if action == "acquire":
                    return _make_response(kind, corr_id, 200, {"granted": False})
                if entry is None or entry.expires_at <= now + _WAITER_TTL_MS // 2:
                    queue[waiter] = LiveWaiter(now + _WAITER_TTL_MS, after)
                    self._object_waiters[address] = queue
                position = list(queue).index(waiter) + 1
                return _make_response(
                    kind, corr_id, 200, {"granted": False, "position": position}
                )
            if queue:
                del queue[waiter]
                if not queue:
                    del self._object_waiters[address]
            self._last_turn_token += 1
            token = str(self._last_turn_token)

        self._object_turns[address] = {
            "token": token,
            "expiresAt": now + lease,
            "waiterId": waiter,
        }
        return _make_response(kind, corr_id, 200, {"granted": True, "turnToken": token})

    async def _handle_object_turn_commit(
        self, corr_id: str, data: dict[str, Any]
    ) -> ResponseEnvelope:
        return await self._handle_object_commit(
            corr_id, data, kind="object.turn.commit"
        )

    async def _handle_object_commit(
        self, corr_id: str, data: dict[str, Any], *, kind: str = "object.commit"
    ) -> ResponseEnvelope:
        try:
            current = self._object_record(data)
            state = Value.model_validate(data.get("state"), strict=True).model_dump_wire()
            result = (
                Value.model_validate(data["result"], strict=True)
                if data.get("result") is not None
                else None
            )
        except ValueError:
            return _error(kind, corr_id, 400, "invalid object commit")
        expected = data.get("expectedVersion")
        token = data.get("turnToken")
        command_id = data.get("commandId")
        fingerprint = data.get("fingerprint")
        if (
            type(expected) is not int
            or not 0 <= expected <= 2**53 - 1
            or (
                kind == "object.turn.commit"
                and (not isinstance(token, str) or not token or "\0" in token)
            )
            or (kind == "object.commit" and token is not None)
            or (command_id is None and (fingerprint is not None or result is not None))
            or (
                command_id is not None
                and (
                    not isinstance(fingerprint, str)
                    or not re.fullmatch("[0-9a-f]{64}", fingerprint)
                )
            )
        ):
            return _error(kind, corr_id, 400, "invalid object commit")
        address = (data["name"], data["key"])
        now = self._clock.now_ms()
        pending = self._actors.head(address, now)
        if is_protected(state) or not state_accepts(current, pending, False):
            return _make_response(kind, corr_id, 409, {"code": "state_protection_conflict"})
        version = current.get("version", 0)
        receipts = current.get("receipts", {})
        if command_id in receipts:
            prior = receipts[command_id]
            if prior["fingerprint"] != fingerprint:
                return _make_response(kind, corr_id, 409, {"code": "command_conflict"})
            return _make_response(
                kind,
                corr_id,
                200,
                {
                    "committed": True,
                    "duplicate": True,
                    "version": prior["version"],
                    "receipt": copy.deepcopy(prior),
                },
            )
        self._expire_object_turns(now)
        turn = self._object_turns.get(address)
        if kind == "object.turn.commit" and (turn is None or turn["token"] != token):
            return _make_response(kind, corr_id, 409, {"code": "turn_lost"})
        if kind == "object.commit" and (
            turn is not None
            or address in self._object_waiters
            or pending is not None
        ):
            return _make_response(kind, corr_id, 409, {"code": "turn_busy"})
        reply = {"committed": False, "duplicate": False, "version": version}
        if version != expected:
            return _make_response(kind, corr_id, 200, reply)
        if version == 2**53 - 1:
            return _make_response(kind, corr_id, 409, {"code": "version_exhausted"})
        reply.update(committed=True, version=version + 1)
        if command_id is not None:
            receipt = {"version": version + 1, "fingerprint": fingerprint}
            if result is not None:
                receipt["result"] = result.model_dump_wire()
            receipts[command_id] = receipt
            reply["receipt"] = copy.deepcopy(receipt)
        self._object_turns.pop(address, None)
        self._objects.setdefault(data["name"], {})[data["key"]] = {
            "version": version + 1,
            "state": state,
            "receipts": receipts,
        }
        return _make_response(kind, corr_id, 200, reply)

    async def _handle_engine_info(
        self, corr_id: str, data: dict[str, Any]
    ) -> ResponseEnvelope:
        capabilities = [
            ENGINE_INFO_CAPABILITY,
            OBJECT_INVOKE_CAPABILITY,
            OBJECT_COORDINATION_CAPABILITY,
            OBJECT_STATE_CAPABILITY,
            OBJECT_TURN_CAPABILITY,
            OBJECT_TURN_FIFO_CAPABILITY,
            COMPENSATION_CAPABILITY,
            LocalCapability.PROMISE_SETTLEMENT_SEQUENCE.value,
            LocalCapability.TASK_ATTEMPT.value,
            TASK_VERSION_ADMISSION_CAPABILITY,
            TASK_VERSION_ROUTING_CAPABILITY,
        ]
        if self._retry_accounting:
            capabilities.append(RETRY_ACCOUNTING_CAPABILITY)
        return _make_response(
            "engine.info",
            corr_id,
            200,
            {
                "protocolVersion": VERSION,
                "engineVersion": "local",
                "instanceId": "local",
                "capabilities": capabilities,
                "scope": ENGINE_INFO_SCOPE,
            },
        )

    async def _handle_task_get(
        self, corr_id: str, data: dict[str, Any]
    ) -> ResponseEnvelope:
        tid = data.get("id", "")
        task = self._tasks.get(tid)
        if task is None:
            return _error("task.get", corr_id, 404, "not found")
        return _make_response(
            "task.get", corr_id, 200, {"task": self._task_to_wire(task)}
        )

    async def _handle_promise_get(
        self, corr_id: str, data: dict[str, Any]
    ) -> ResponseEnvelope:
        pid = data.get("id", "")
        p = self._promise_raw(pid)
        if p is None:
            return _error("promise.get", corr_id, 404, f"promise not found: {pid}")
        limit = data.get("journalLimit", 0)
        if type(limit) is not int or not 0 <= limit <= _JOURNAL_LIMIT:
            return _error("promise.get", corr_id, 400, "invalid journal limit")
        body: dict[str, Any] = {"promise": self._promise_to_wire(p)}
        tail = self._journal_tail(pid, limit, body)
        if tail:
            body["journalTail"] = tail
        return _make_response("promise.get", corr_id, 200, body)

    def _journal_tail(
        self, promise_id: str, limit: int, body: dict[str, Any]
    ) -> list[dict[str, Any]]:
        if limit <= 1:
            return []
        parent, _, suffix = promise_id.rpartition("/")
        if not parent or re.fullmatch(r"0|[1-9][0-9]*", suffix) is None:
            return []
        try:
            start = int(suffix)
        except ValueError:
            return []
        size = (
            len(json.dumps(body, separators=(",", ":")))
            + len(json.dumps({"journalTail": []}, separators=(",", ":")))
            + 1
        )
        tail: list[dict[str, Any]] = []
        for seq in range(start + 1, start + limit):
            child = self._promise_raw(f"{parent}/{seq}")
            if child is None:
                break
            entry = self._promise_to_wire(child)
            size += len(json.dumps(entry, separators=(",", ":"))) + 1
            if size > _JOURNAL_REPLY_BYTES:
                break
            tail.append(entry)
        return tail

    async def _handle_promise_search(
        self, corr_id: str, data: dict[str, Any]
    ) -> ResponseEnvelope:
        state = data.get("state")
        tags = data.get("tags") or {}
        limit = min(data.get("limit") or 100, 1000)
        cursor = data.get("cursor")
        all_ids = sorted(
            pid
            for pid, p in self._promises.items()
            if (state is None or p["state"] == state)
            and all(p.get("tags", {}).get(k) == v for k, v in tags.items())
        )
        ids = [pid for pid in all_ids if cursor is None or pid > cursor]
        page = ids[:limit]
        body: dict[str, Any] = {
            "promises": [self._promise_to_wire(self._promises[pid]) for pid in page]
        }
        if len(page) < len(ids):
            body["cursor"] = page[-1]
        body.update(
            {
                "inventoryToken": "local-v1",
                "inventoryRevision": 0,
                "inventoryCount": len(all_ids),
                "inventoryComplete": "cursor" not in body,
            }
        )
        return _make_response("promise.search", corr_id, 200, body)

    async def _handle_promise_create(
        self, corr_id: str, data: dict[str, Any]
    ) -> ResponseEnvelope:
        pid = data.get("id", "")
        if not pid:
            return _error("promise.create", corr_id, 400, "id is required")

        tags = data.get("tags", {})
        if self._tags_timer_targeted(tags):
            return _error("promise.create", corr_id, 400, "bad request")
        if isinstance(tags, dict) and FUNCTION_VERSION_TAG in tags:
            try:
                validate_function_version(tags[FUNCTION_VERSION_TAG])
            except (TypeError, ValueError):
                return _make_response(
                    "promise.create",
                    corr_id,
                    400,
                    {
                        "code": "invalid_function_version",
                        "reason": "invalid_function_version",
                    },
                )

        existing = self._promise_raw(pid)
        if existing is not None:
            return _make_response(
                "promise.create",
                corr_id,
                200,
                {"promise": self._promise_to_wire(existing)},
            )

        now = self._clock.now_ms()
        timeout_at = data.get("timeoutAt", now + 24 * 3600 * 1000)
        is_timer = isinstance(tags, dict) and tags.get(TIMER_TAG) == "true"
        pending = timeout_at > now
        if pending:
            if is_timer:
                if len(self._timer_tasks) >= self._max_pending_timers:
                    return _error(
                        "promise.create", corr_id, 429, "too many pending timers"
                    )

        p: dict[str, Any] = {
            "id": pid,
            "state": "pending"
            if pending
            else ("resolved" if is_timer else "rejected_timedout"),
            "param": data.get("param", {}),
            "value": {},
            "tags": tags,
            "timeoutAt": timeout_at,
            "createdAt": min(now, timeout_at),
        }
        if not pending:
            p["settledAt"] = timeout_at
            self._assign_settlement_seq_nolock(p)
        self._promises[pid] = p

        if pending:
            if is_timer:
                self._defer(lambda: self._start_timer_task(pid, timeout_at))

        # Auto-create task + dispatch execute when workflow:target is set,
        # mirroring the server's apply_promise_create behavior. This makes
        # LFC-created child promises wake up a worker without an explicit
        # task.create round-trip.
        target = tags.get("workflow:target", "") if isinstance(tags, dict) else ""
        if target:
            if pid not in self._tasks:
                self._tasks[pid] = {
                    "id": pid,
                    "state": "pending" if pending else "fulfilled",
                    "version": 0,
                    "resumes": [],
                    "ttl": 30_000,
                    "pid": None,
                }
            if pending:
                subject = self._execute_subject_nolock(
                    self._tasks[pid], tags, target, now
                )
                raw = json.dumps(
                    {
                        "kind": "execute",
                        "head": {"serverUrl": ""},
                        "data": {"task": {"id": pid, "version": 0}},
                    }
                ).encode()
                self._schedule_push(subject, raw)

        self._notify_state_changed()
        return _make_response(
            "promise.create", corr_id, 200, {"promise": self._promise_to_wire(p)}
        )

    async def _handle_promise_settle(
        self, corr_id: str, data: dict[str, Any]
    ) -> ResponseEnvelope:
        pid = data.get("id", "")
        state = data.get("state", "")
        value = data.get("value", {})

        p = self._promise_raw(pid)
        if p is None:
            return _error("promise.settle", corr_id, 404, f"promise not found: {pid}")

        refusal = self._refuse_open_compensation(pid, "promise.settle", corr_id)
        if refusal is not None:
            return refusal

        if p["state"] != "pending":
            return _make_response(
                "promise.settle", corr_id, 200, {"promise": self._promise_to_wire(p)}
            )

        self._settle_promise_nolock(pid, state, value)
        self._schedule_unblock(pid)
        return _make_response(
            "promise.settle", corr_id, 200, {"promise": self._promise_to_wire(p)}
        )

    async def _handle_promise_register_listener(
        self, corr_id: str, data: dict[str, Any]
    ) -> ResponseEnvelope:
        awaited = data.get("awaited", "")
        address = data.get("address", "")
        p = self._promise_raw(awaited)
        if p is None:
            return _error(
                "promise.register_listener",
                corr_id,
                404,
                f"promise not found: {awaited}",
            )

        if not self._is_external(p):
            return _error(
                "promise.register_listener",
                corr_id,
                422,
                "awaited promise is not external",
            )

        if p["state"] != "pending":
            # Already settled - push immediately
            wire = self._promise_to_wire(p)
            msg = json.dumps(
                {
                    "kind": "unblock",
                    "head": {"serverUrl": ""},
                    "data": {"promise": wire},
                }
            ).encode()
            self._schedule_push(address, msg)
        else:
            listeners = self._listeners.setdefault(awaited, [])
            if address not in listeners:
                listeners.append(address)
        return _make_response("promise.register_listener", corr_id, 200, {})

    async def _handle_task_acquire(
        self, corr_id: str, data: dict[str, Any]
    ) -> ResponseEnvelope:
        tid = data.get("id", "")
        # The engine treats a missing version as -1, which no task matches.
        version = data.get("version", -1)
        pid = data.get("pid", "")
        ttl = data.get("ttl", 30_000)

        t = self._tasks.get(tid)
        if t is None:
            p = self._promise_raw(tid)
            if p is None:
                return _error("task.acquire", corr_id, 404, f"task not found: {tid}")
            t = {
                "id": tid,
                "state": "pending",
                "version": 0,
                "resumes": [],
                "ttl": ttl,
                "pid": None,
            }

        if not self._backing_promise_ok(tid):
            return _error("task.acquire", corr_id, 409, "conflict")

        # A delivery for an older version must not claim a task the engine
        # would refuse.
        if t["state"] != "pending" or t["version"] != version:
            return _error("task.acquire", corr_id, 409, "conflict")

        now = self._clock.now_ms()
        next_retry_at = t.get("next_retry_at")
        if next_retry_at is not None and next_retry_at > now:
            return _error("task.acquire", corr_id, 409, "conflict")
        p = self._promise_raw(tid)
        required_version = (
            self._function_version_tag(p.get("tags", {})) if p is not None else None
        )
        if required_version is not None:
            try:
                declaration = _WORKER_DECLARATION_ADAPTER.validate_python(
                    data.get("declaration", [])
                )
            except ValidationError:
                return _make_response(
                    "task.acquire",
                    corr_id,
                    400,
                    {
                        "code": "invalid_worker_declaration",
                        "reason": "invalid_worker_declaration",
                    },
                )
            required_function = (
                p.get("tags", {}).get("workflow:fn", "") if p is not None else ""
            )
            if not any(
                pair.function == required_function and pair.version == required_version
                for pair in declaration
            ):
                return _make_response(
                    "task.acquire",
                    corr_id,
                    409,
                    {
                        "code": "version_mismatch",
                        "reason": "version_mismatch",
                    },
                )
        # A refused acquire leaves no task behind, as the engine has none.
        self._tasks[tid] = t
        t["state"] = "acquired"
        t["pid"] = pid
        t["ttl"] = ttl
        t["version"] = t.get("version", 0) + 1
        t["lease_expires_at"] = now + ttl
        t["resumes"] = []
        t.pop("parked", None)
        self._begin_attempt_nolock(t)
        self._cancel_retry_timer(tid)

        resp_data: dict[str, Any] = {"task": self._task_to_wire(t)}
        if p is not None:
            resp_data["promise"] = self._promise_to_wire(p)
        return _make_response("task.acquire", corr_id, 200, resp_data)

    async def _handle_task_release(
        self, corr_id: str, data: dict[str, Any]
    ) -> ResponseEnvelope:
        tid = data.get("id", "")
        t = self._tasks.get(tid)
        if t is None:
            return _error("task.release", corr_id, 404, f"task not found: {tid}")

        if not self._backing_promise_ok(tid):
            return _error("task.release", corr_id, 409, "conflict")
        if t.get("state") != "acquired" or t.get("version") != data.get("version"):
            return _error("task.release", corr_id, 409, "conflict")

        decision: TaskRetryDecision | None = None
        if self._retry_accounting and data.get("retry") is not None:
            try:
                decision = TaskRetryDecision.model_validate(data["retry"])
            except ValidationError:
                return _error("task.release", corr_id, 400, "invalid retry decision")

        if decision is not None:
            retained_policy = t.get("policy_id")
            if retained_policy is not None and retained_policy != decision.policy_id:
                return _make_response(
                    "task.release",
                    corr_id,
                    409,
                    {
                        "code": "retry_policy_mismatch",
                        "message": "retry policy mismatch",
                        "expectedPolicyId": retained_policy,
                        "providedPolicyId": decision.policy_id,
                    },
                )
            t["attempt_count"] = t.get("attempt_count", 0) + 1
            t["policy_id"] = decision.policy_id
            t["failure_class"] = decision.failure_class
            t["next_retry_at"] = self._clock.now_ms() + decision.retry_after

        t["state"] = "pending"
        t["pid"] = None
        t["ttl"] = None
        t["lease_expires_at"] = None
        t["attempt_ended"] = True
        now = self._clock.now_ms()
        self._defer(lambda: self._schedule_retry_offer(t, now))
        return _make_response(
            "task.release", corr_id, 200, {"task": self._task_to_wire(t)}
        )

    async def _handle_task_fulfill(
        self, corr_id: str, data: dict[str, Any]
    ) -> ResponseEnvelope:
        tid = data.get("id", "")
        action = data.get("action", {})

        # Accept both the legacy flat shape `{id, state, value}` and the
        # canonical nested envelope `{kind: "promise.settle", data: {...}}`
        # that the real server requires.
        if isinstance(action, dict) and action.get("kind") == "promise.settle":
            action = action.get("data", {})

        t = self._tasks.get(tid)
        if t is None:
            return _error("task.fulfill", corr_id, 404, f"task not found: {tid}")

        # The engine checks the task's own promise before the version, so a
        # fulfill on a task whose promise settled or expired is refused no
        # matter which promise the action targets.
        if not self._backing_promise_ok(tid):
            return _error("task.fulfill", corr_id, 409, "conflict")

        if t.get("state") != "acquired" or t.get("version") != data.get("version"):
            return _error("task.fulfill", corr_id, 409, "conflict")

        if not isinstance(action, dict) or not action:
            return _error("task.fulfill", corr_id, 400, "action is required")

        promise_id = action.get("id", "")
        if not promise_id:
            return _error("task.fulfill", corr_id, 400, "action.id is required")

        if not self._backing_promise_ok(promise_id):
            return _error(
                "task.fulfill",
                corr_id,
                409,
                f"settle-target promise unavailable: {promise_id}",
            )

        refusal = self._refuse_open_compensation(promise_id, "task.fulfill", corr_id)
        if refusal is not None:
            return refusal

        p = self._promise_raw(promise_id)
        state = action.get("state", "resolved")
        value = action.get("value", {})

        t["state"] = "fulfilled"
        t["pid"] = None
        t["ttl"] = None
        t["lease_expires_at"] = None
        self._cancel_retry_timer(tid)
        if p["state"] == "pending":
            self._settle_promise_nolock(promise_id, state, value)
            self._schedule_unblock(promise_id)
        return _make_response(
            "task.fulfill", corr_id, 200, {"task": self._task_to_wire(t)}
        )

    async def _handle_task_suspend(
        self, corr_id: str, data: dict[str, Any]
    ) -> ResponseEnvelope:
        tid = data.get("id", "")
        actions = data.get("actions", [])

        t = self._tasks.get(tid)
        if t is None:
            return _error("task.suspend", corr_id, 404, f"task not found: {tid}")

        if not self._backing_promise_ok(tid):
            return _error("task.suspend", corr_id, 409, "conflict")

        if t.get("state") != "acquired" or t.get("version") != data.get("version"):
            return _error("task.suspend", corr_id, 409, "conflict")

        # Pre-validate that every awaited promise referenced in actions is
        # distinct, exists, and is external. This is distinct from the
        # backing-promise check above: it rejects a suspend request that
        # awaits an unknown or internal promise, regardless of the requesting
        # task's own backing promise state.
        normalized_actions = []
        seen_awaited: set[str] = set()
        for action in actions:
            if (
                isinstance(action, dict)
                and action.get("kind") == "promise.register_callback"
            ):
                action = action.get("data", {})
            normalized_actions.append(action)
            awaited = action.get("awaited", "") if isinstance(action, dict) else ""
            if not awaited:
                continue
            if awaited in seen_awaited:
                return _error(
                    "task.suspend", corr_id, 400, "awaited promise ids must be distinct"
                )
            seen_awaited.add(awaited)
            awaited_p = self._promise_raw(awaited)
            if awaited_p is None:
                return _error(
                    "task.suspend",
                    corr_id,
                    422,
                    f"awaited promise not found: {awaited}",
                )
            if not self._is_external(awaited_p):
                return _error(
                    "task.suspend",
                    corr_id,
                    422,
                    f"awaited promise is not external: {awaited}",
                )

        t["state"] = "suspended"
        t["pid"] = None
        t["ttl"] = None
        t["lease_expires_at"] = None
        t["attempt_ended"] = False

        for action in normalized_actions:
            awaiter = action.get("awaiter", "")
            awaited = action.get("awaited", "")
            if not awaiter or not awaited:
                continue
            awaited_p = self._promise_raw(awaited)
            if awaited_p is not None and awaited_p["state"] != "pending":
                # Already settled - schedule resume immediately
                self._defer(
                    lambda awaiter=awaiter: asyncio.create_task(
                        self._resume_task_async(awaiter)
                    )
                )
            else:
                existing = self._callbacks.setdefault(awaited, [])
                if awaiter not in existing:
                    existing.append(awaiter)

        return _make_response(
            "task.suspend", corr_id, 200, {"task": self._task_to_wire(t)}
        )

    async def _handle_task_heartbeat(
        self, corr_id: str, data: dict[str, Any]
    ) -> ResponseEnvelope:
        now = self._clock.now_ms()
        pid = data.get("pid", "")
        for item in data.get("tasks", []):
            task = self._tasks.get(item.get("id", ""))
            if task is None or task.get("state") != "acquired":
                continue
            if task.get("pid") != pid or task.get("version") != item.get("version"):
                continue
            task["lease_expires_at"] = now + task.get("ttl", 0)
        return _make_response("task.heartbeat", corr_id, 200, {})

    async def _handle_task_create(
        self, corr_id: str, data: dict[str, Any]
    ) -> ResponseEnvelope:
        action = data.get("action", {})
        if isinstance(action, dict) and action.get("kind") == "promise.create":
            action = action.get("data", {})
        pid = data.get("pid", "")
        ttl = data.get("ttl", 30_000)

        promise_id = action.get("id", "")
        if not promise_id:
            return _error("task.create", corr_id, 400, "action.id is required")

        action_tags = action.get("tags", {})
        if (
            not isinstance(action_tags, dict)
            or not action_tags.get("workflow:target", "")
            or self._tags_timer_targeted(action_tags)
        ):
            return _error("task.create", corr_id, 400, "bad request")

        existing_p = self._promise_raw(promise_id)
        if existing_p is not None:
            target = existing_p.get("tags", {}).get("workflow:target", "")
            if not target:
                return _error("task.create", corr_id, 422, "promise has no target")

            existing_t = self._tasks.get(promise_id)
            if existing_t is None:
                return _error(
                    "task.create", corr_id, 409, "task missing for targeted promise"
                )

            if existing_t["state"] == "pending":
                next_retry_at = existing_t.get("next_retry_at")
                if next_retry_at is not None and next_retry_at > self._clock.now_ms():
                    return _error("task.create", corr_id, 409, "retry is not due")
                required_version = self._function_version_tag(
                    existing_p.get("tags", {})
                )
                if required_version is not None:
                    action_version = self._function_version_tag(action_tags)
                    if action_version != required_version or action_tags.get(
                        "workflow:fn", ""
                    ) != existing_p.get("tags", {}).get("workflow:fn", ""):
                        return _make_response(
                            "task.create",
                            corr_id,
                            409,
                            {
                                "code": "version_mismatch",
                                "reason": "version_mismatch",
                            },
                        )
                existing_t["state"] = "acquired"
                existing_t["version"] = existing_t.get("version", 0) + 1
                existing_t["resumes"] = []
                existing_t["ttl"] = ttl
                existing_t["pid"] = pid
                existing_t["lease_expires_at"] = self._clock.now_ms() + ttl
                existing_t.pop("parked", None)
                self._begin_attempt_nolock(existing_t)
                self._cancel_retry_timer(promise_id)
            elif existing_t["state"] != "fulfilled":
                return _error("task.create", corr_id, 409, "task already acquired")

            return _make_response(
                "task.create",
                corr_id,
                200,
                {
                    "task": self._task_to_wire(existing_t),
                    "promise": self._promise_to_wire(existing_p),
                },
            )

        now = self._clock.now_ms()
        timeout_at = action.get("timeoutAt", now + 24 * 3600 * 1000)
        pending = timeout_at > now
        p: dict[str, Any] = {
            "id": promise_id,
            "state": "pending" if pending else "rejected_timedout",
            "param": action.get("param", {}),
            "value": {},
            "tags": action.get("tags", {}),
            "timeoutAt": timeout_at,
            "createdAt": min(now, timeout_at),
        }
        if not pending:
            p["settledAt"] = timeout_at
            self._assign_settlement_seq_nolock(p)
        self._promises[promise_id] = p

        if pending:
            t: dict[str, Any] = {
                "id": promise_id,
                "state": "acquired",
                "version": 1,
                "resumes": [],
                "ttl": ttl,
                "pid": pid,
                "lease_expires_at": now + ttl,
            }
            self._begin_attempt_nolock(t)
        else:
            t = {
                "id": promise_id,
                "state": "fulfilled",
                "version": 0,
                "resumes": [],
                "ttl": None,
                "pid": None,
            }
        self._tasks[promise_id] = t
        return _make_response(
            "task.create",
            corr_id,
            200,
            {"task": self._task_to_wire(t), "promise": self._promise_to_wire(p)},
        )

    async def _handle_schedule_create(
        self, corr_id: str, data: dict[str, Any]
    ) -> ResponseEnvelope:
        sid = data.get("id", "")
        if not sid:
            return _error("schedule.create", corr_id, 400, "id is required")

        promise_tags = data.get("promiseTags", {})
        if self._tags_timer_targeted(promise_tags):
            return _error("schedule.create", corr_id, 400, "bad request")

        existing = self._schedules.get(sid)
        if existing is not None:
            return _make_response(
                "schedule.create", corr_id, 200, {"schedule": dict(existing)}
            )

        cron_expr = data.get("cron", "")
        now = self._clock.now_ms()
        now_sec = now / 1000.0
        try:
            itr = croniter(cron_expr, now_sec)
            next_ts_sec = itr.get_next(float)
        except (ValueError, KeyError):
            return _error("schedule.create", corr_id, 400, "invalid cron expression")

        if next_ts_sec <= now_sec:
            return _error(
                "schedule.create",
                corr_id,
                400,
                "cron expression has no future occurrence",
            )

        next_run_at = int(next_ts_sec * 1000)
        s: dict[str, Any] = {
            "id": sid,
            "cron": cron_expr,
            "promiseId": data.get("promiseId", ""),
            "promiseTimeout": data.get("promiseTimeout", now + 24 * 3600 * 1000),
            "promiseParam": data.get("promiseParam", {}),
            "promiseTags": data.get("promiseTags", {}),
            "createdAt": now,
            "nextRunAt": next_run_at,
        }
        self._schedules[sid] = s
        return _make_response("schedule.create", corr_id, 200, {"schedule": dict(s)})

    async def _handle_schedule_get(
        self, corr_id: str, data: dict[str, Any]
    ) -> ResponseEnvelope:
        sid = data.get("id", "")
        s = self._schedules.get(sid)
        if s is None:
            return _error("schedule.get", corr_id, 404, f"schedule not found: {sid}")
        return _make_response("schedule.get", corr_id, 200, {"schedule": dict(s)})

    async def _handle_schedule_delete(
        self, corr_id: str, data: dict[str, Any]
    ) -> ResponseEnvelope:
        sid = data.get("id", "")
        if sid not in self._schedules:
            return _error("schedule.delete", corr_id, 404, f"schedule not found: {sid}")
        del self._schedules[sid]
        return _make_response("schedule.delete", corr_id, 200, {})

    async def _handle_promise_register_callback(
        self, corr_id: str, data: dict[str, Any]
    ) -> ResponseEnvelope:
        """Register a callback: when awaited_id settles, resume awaiter_id.

        This is a direct API for callers that want to register a callback
        without going through task.suspend. The awaiter_id must correspond
        to a known task; when the awaited promise settles that task receives
        an execute push.
        """
        awaited = data.get("awaited", "")
        awaiter = data.get("awaiter", "")
        if not awaited or not awaiter:
            return _error(
                "promise.register_callback",
                corr_id,
                400,
                "awaited and awaiter are required",
            )

        awaited_p = self._promise_raw(awaited)
        if awaited_p is None:
            return _error(
                "promise.register_callback",
                corr_id,
                404,
                f"promise not found: {awaited}",
            )

        if not self._is_external(awaited_p):
            return _error(
                "promise.register_callback",
                corr_id,
                422,
                "awaited promise is not external",
            )

        if awaited_p["state"] != "pending":
            # Already settled - schedule resume immediately
            self._defer(
                lambda awaiter=awaiter: asyncio.create_task(
                    self._resume_task_async(awaiter)
                )
            )
        else:
            existing = self._callbacks.setdefault(awaited, [])
            if awaiter not in existing:
                existing.append(awaiter)

        return _make_response("promise.register_callback", corr_id, 200, {})

    async def _handle_worker_announce(
        self, corr_id: str, data: dict[str, Any]
    ) -> ResponseEnvelope:
        group = data.get("group", "")
        if not isinstance(group, str) or not group:
            return _error("worker.announce", corr_id, 400, "bad request")
        try:
            declaration = _WORKER_DECLARATION_ADAPTER.validate_python(
                data.get("declaration", [])
            )
        except ValidationError:
            return _make_response(
                "worker.announce",
                corr_id,
                400,
                {
                    "code": "invalid_worker_declaration",
                    "reason": "invalid_worker_declaration",
                },
            )
        matched: list[str] = []
        truncated = False
        for task in self._tasks.values():
            parked = task.get("parked")
            if task.get("state") != "pending" or not isinstance(parked, dict):
                continue
            for pair in declaration:
                if pair.version is None:
                    continue
                if pair.function != parked.get(
                    "function"
                ) or pair.version != parked.get("version"):
                    continue
                expected = f"nats://{versioned_worker_subject(group, pair.version)}"
                if parked.get("subject") != expected:
                    continue
                if len(matched) >= MAX_WORKER_DECLARATION_PAIRS:
                    truncated = True
                    break
                matched.append(task["id"])
                break
            if truncated:
                break
        for task_id in matched:
            self._defer(
                lambda task_id=task_id: asyncio.create_task(
                    self._resume_task_async(task_id)
                )
            )
        return _make_response(
            "worker.announce",
            corr_id,
            200,
            {"reoffered": len(matched), "truncated": truncated},
        )

    # ------------------------------------------------------------------
    # Compensation
    # ------------------------------------------------------------------

    @staticmethod
    def _compensation_clone(record: dict[str, Any]) -> dict[str, Any]:
        return copy.deepcopy(record)

    def _compensation_error_response(
        self,
        kind: str,
        corr_id: str,
        status: int,
        code: str,
        message: str,
        record: dict[str, Any] | None = None,
    ) -> ResponseEnvelope:
        data: dict[str, Any] = {"code": code, "message": message}
        if record is not None:
            data["compensation"] = self._compensation_clone(record)
        return _make_response(kind, corr_id, status, data)

    def _open_compensation(self, run_id: str) -> dict[str, Any] | None:
        record = self._compensations.get(run_id)
        if record is None:
            return None
        if record.get("outcome") is not None or record.get("phase") == "interrupted":
            return None
        return record

    def _refuse_open_compensation(
        self, run_id: str, kind: str, corr_id: str
    ) -> ResponseEnvelope | None:
        record = self._open_compensation(run_id)
        if record is None:
            return None
        return self._compensation_error_response(
            kind,
            corr_id,
            409,
            "compensation_open",
            "root settlement is refused while compensation is open",
            record,
        )

    def _require_compensation_lease(
        self, data: dict[str, Any], kind: str, corr_id: str
    ) -> ResponseEnvelope | None:
        task = self._tasks.get(data.get("id", ""))
        if task is None or task.get("state") != "acquired":
            return self._compensation_error_response(
                kind, corr_id, 409, "not_acquired", "run has no acquired lease"
            )
        if task.get("pid") != data.get("pid") or task.get("version") != data.get(
            "version"
        ):
            return self._compensation_error_response(
                kind,
                corr_id,
                409,
                "lease_holder_mismatch",
                "only the current lease holder may write compensation",
            )
        return None

    @staticmethod
    def _local_failure(value: Any) -> dict[str, Any]:
        if not isinstance(value, dict):
            return {"value": {}}
        child_id = value.get("childId")
        raw_value = value.get("value")
        failure: dict[str, Any] = {}
        if isinstance(child_id, str) and child_id:
            failure["childId"] = child_id
        failure["value"] = raw_value if isinstance(raw_value, dict) else {}
        return failure

    @staticmethod
    def _compensation_digest(prefix: str, value: Any) -> str:
        import hashlib

        encoded = json.dumps(
            value, sort_keys=True, separators=(",", ":"), default=str
        ).encode("utf-8")
        return hashlib.sha256(prefix + b"\x00" + encoded).hexdigest()

    def _compensation_intent(
        self,
        record_version: int,
        original_failure: dict[str, Any],
        actions: list[dict[str, Any]],
    ) -> str:
        return self._compensation_digest(
            b"local-compensation-intent-v1",
            {
                "recordVersion": record_version,
                "originalFailure": original_failure,
                "actions": [
                    {
                        "actionId": action["actionId"],
                        "targetChildId": action["targetChildId"],
                        "compensationChildId": action["compensationChildId"],
                        "declarationIndex": action["declarationIndex"],
                        "order": action["order"],
                        "group": action.get("group", ""),
                    }
                    for action in actions
                ],
            },
        )

    def _compensation_intervention_digest(
        self,
        action_id: str,
        failure: dict[str, Any],
        evidence: str | None,
        allowed_resolutions: list[str],
        external_wait_id: str | None,
    ) -> str:
        return self._compensation_digest(
            b"local-compensation-intervention-v1",
            {
                "actionId": action_id,
                "failure": failure,
                "evidence": evidence or "",
                "allowedResolutions": allowed_resolutions,
                "externalWaitId": external_wait_id or "",
            },
        )

    def _compensation_resolution_digest(
        self,
        action_id: str,
        resolution: str,
        evidence: str | None,
        action_outcome: str | None,
    ) -> str:
        return self._compensation_digest(
            b"local-compensation-resolution-v1",
            {
                "actionId": action_id,
                "resolution": resolution,
                "evidence": evidence or "",
                "actionOutcome": action_outcome or "",
            },
        )

    @staticmethod
    def _default_allowed_resolutions() -> list[str]:
        return ["mark_completed", "mark_failed", "retry"]

    def _worker_may_settle_unknown(
        self, record: dict[str, Any], action: dict[str, Any]
    ) -> bool:
        if action.get("state") != "unknown" or action.get("outcome") != "unknown":
            return False
        action_id = action.get("actionId")
        history = [
            *(record.get("interventions") or []),
            *(
                [record["intervention"]]
                if isinstance(record.get("intervention"), dict)
                else []
            ),
        ]
        latest = next(
            (
                entry
                for entry in reversed(history)
                if entry.get("actionId") == action_id
            ),
            None,
        )
        if latest is None or latest.get("status") != "resolved":
            return False
        resolution = latest.get("resolution")
        retained = latest.get("resolutionDigest")
        if not isinstance(resolution, str) or retained is None:
            return False
        return retained == self._compensation_resolution_digest(
            action_id, resolution, latest.get("resolutionEvidence"), None
        )

    def _open_intervention(
        self,
        record: dict[str, Any],
        action_id: str,
        failure: dict[str, Any],
        evidence: str | None,
        allowed_resolutions: list[str],
        external_wait_id: str | None,
        now: int,
    ) -> None:
        current = record.get("intervention")
        if isinstance(current, dict) and current.get("status") == "open":
            return
        resolutions = (
            list(allowed_resolutions)
            if allowed_resolutions
            else self._default_allowed_resolutions()
        )
        digest = self._compensation_intervention_digest(
            action_id, failure, evidence, resolutions, external_wait_id
        )
        intervention: dict[str, Any] = {
            "actionId": action_id,
            "failure": failure,
            "allowedResolutions": resolutions,
            "status": "open",
            "openedAt": now,
            "intentDigest": digest,
        }
        if evidence:
            intervention["evidence"] = evidence
        if external_wait_id:
            intervention["externalWaitId"] = external_wait_id
        record["intervention"] = intervention
        record["interventions"] = [*(record.get("interventions") or []), intervention]
        record["blockingActionId"] = action_id

    def _sync_intervention_history(
        self, record: dict[str, Any], current: dict[str, Any]
    ) -> None:
        history = list(record.get("interventions") or [])
        found = -1
        for index in range(len(history) - 1, -1, -1):
            entry = history[index]
            if (
                entry.get("actionId") == current.get("actionId")
                and entry.get("openedAt") == current.get("openedAt")
                and entry.get("intentDigest") == current.get("intentDigest")
            ):
                found = index
                break
        if found >= 0:
            history[found] = current
        else:
            history.append(current)
        record["interventions"] = history

    def _settle_root_for_compensation(self, record: dict[str, Any], now: int) -> None:
        if record.get("outcome") in ("completed", "compensation_failed"):
            root = self._promises.get(record["id"])
            if root is not None and root["state"] == "pending":
                original = record.get("originalFailure") or {}
                self._settle_promise_nolock(
                    record["id"],
                    "rejected",
                    original.get("value") or {},
                    settled_at_ms=now,
                )
                self._schedule_unblock(record["id"])
                task = self._tasks.get(record["id"])
                if task is not None and task.get("state") != "fulfilled":
                    task["state"] = "fulfilled"
                    task["pid"] = None
                    task["ttl"] = None
                    task["lease_expires_at"] = None
                    self._cancel_retry_timer(record["id"])
        root = self._promises.get(record["id"])
        if root is not None:
            record["rootState"] = root["state"]
            record["settledAt"] = root.get("settledAt")

    def _recompute_compensation(
        self,
        record: dict[str, Any],
        allowed_resolutions: list[str],
        now: int,
    ) -> None:
        if record.get("phase") == "interrupted":
            return
        actions = record.get("actions") or []
        failed = next(
            (action for action in actions if action.get("state") == "failed"),
            None,
        )
        any_report = any(action.get("state") != "not_started" for action in actions)
        all_completed = bool(actions) and all(
            action.get("state") == "completed" for action in actions
        )
        current = record.get("intervention")
        current_open = (
            current
            if isinstance(current, dict) and current.get("status") == "open"
            else None
        )

        if failed is not None:
            if current_open is None:
                failure = failed.get("failure") or {
                    "childId": failed.get("targetChildId"),
                    "value": {},
                }
                self._open_intervention(
                    record,
                    failed["actionId"],
                    failure,
                    failed.get("evidence"),
                    failed.get("allowedResolutions") or allowed_resolutions,
                    None,
                    now,
                )
            record["phase"] = "compensation_failed"
            record["outcome"] = "compensation_failed"
            if record.get("terminalAt") is None:
                record["terminalAt"] = now
            intervention = record.get("intervention")
            record["blockingActionId"] = (
                intervention.get("actionId")
                if isinstance(intervention, dict)
                and intervention.get("status") == "open"
                else failed["actionId"]
            )
            record.pop("externalWaitId", None)
            record.pop("waitReason", None)
        else:
            open_after = current_open
            if open_after is None:
                unknown = next(
                    (
                        action
                        for action in actions
                        if action.get("state") == "unknown"
                        and not self._worker_may_settle_unknown(record, action)
                    ),
                    None,
                )
                if unknown is not None:
                    failure = unknown.get("failure") or {
                        "childId": unknown.get("targetChildId"),
                        "value": {},
                    }
                    self._open_intervention(
                        record,
                        unknown["actionId"],
                        failure,
                        unknown.get("evidence"),
                        unknown.get("allowedResolutions") or allowed_resolutions,
                        None,
                        now,
                    )
                    open_after = record.get("intervention")
            if open_after is not None:
                record["phase"] = "needs_intervention"
                record["outcome"] = None
                record["terminalAt"] = None
                record["blockingActionId"] = open_after.get("actionId")
                action = next(
                    (
                        candidate
                        for candidate in actions
                        if candidate.get("actionId") == open_after.get("actionId")
                    ),
                    None,
                )
                if action is not None and action.get("externalWaitId") is not None:
                    record["externalWaitId"] = action.get("externalWaitId")
                    record["waitReason"] = action.get("waitReason")
                elif open_after.get("externalWaitId") is not None:
                    record["externalWaitId"] = open_after.get("externalWaitId")
                    record.pop("waitReason", None)
                else:
                    record.pop("externalWaitId", None)
                    record.pop("waitReason", None)
            elif all_completed:
                record["phase"] = "completed"
                record["outcome"] = "completed"
                if record.get("terminalAt") is None:
                    record["terminalAt"] = now
                record["blockingActionId"] = None
                record.pop("externalWaitId", None)
                record.pop("waitReason", None)
            else:
                in_progress = next(
                    (
                        action
                        for action in actions
                        if action.get("state") == "in_progress"
                    ),
                    None,
                )
                unknown_action = next(
                    (action for action in actions if action.get("state") == "unknown"),
                    None,
                )
                record["outcome"] = None
                record["terminalAt"] = None
                if in_progress is not None:
                    in_progress_actions = [
                        action
                        for action in actions
                        if action.get("state") == "in_progress"
                    ]
                    waiting = bool(in_progress_actions) and all(
                        action.get("externalWaitId") is not None
                        for action in in_progress_actions
                    )
                    waiting_action = next(
                        (
                            action
                            for action in in_progress_actions
                            if action.get("externalWaitId") is not None
                        ),
                        None,
                    )
                    record["phase"] = "waiting" if waiting else "running"
                    if waiting_action is not None:
                        record["externalWaitId"] = waiting_action.get("externalWaitId")
                        record["waitReason"] = waiting_action.get("waitReason")
                    else:
                        record.pop("externalWaitId", None)
                        record.pop("waitReason", None)
                    if record.get("blockingActionId") is None:
                        record["blockingActionId"] = in_progress["actionId"]
                elif unknown_action is not None:
                    record["phase"] = "running"
                    record.pop("externalWaitId", None)
                    record.pop("waitReason", None)
                else:
                    record["phase"] = "running" if any_report else "declared"
                    record.pop("externalWaitId", None)
                    record.pop("waitReason", None)
        record["updatedAt"] = now
        self._settle_root_for_compensation(record, now)

    async def _handle_compensation_begin(
        self, corr_id: str, data: dict[str, Any]
    ) -> ResponseEnvelope:
        kind = "compensation.begin"
        run_id = data.get("id")
        if not isinstance(run_id, str) or not run_id:
            return self._compensation_error_response(
                kind, corr_id, 400, "invalid_argument", "id is required"
            )
        if data.get("recordVersion") != COMPENSATION_RECORD_VERSION:
            return self._compensation_error_response(
                kind,
                corr_id,
                400,
                "unsupported_compensation_version",
                "unsupported compensation record version",
            )
        if data.get("originalFailure") is None:
            return self._compensation_error_response(
                kind,
                corr_id,
                400,
                "invalid_argument",
                "originalFailure is required",
            )
        root = self._promises.get(run_id)
        if root is None:
            return self._compensation_error_response(
                kind, corr_id, 404, "not_found", "run not found"
            )
        raw_actions = data.get("actions")
        if not isinstance(raw_actions, list):
            return self._compensation_error_response(
                kind, corr_id, 400, "invalid_argument", "actions must be an array"
            )
        if len(raw_actions) > COMPENSATION_MAX_ACTIONS:
            return self._compensation_error_response(
                kind,
                corr_id,
                400,
                "invalid_argument",
                f"compensation plan must contain at most {COMPENSATION_MAX_ACTIONS} actions",
            )
        original_failure = self._local_failure(data.get("originalFailure"))
        actions: list[dict[str, Any]] = []
        seen: set[str] = set()
        for index, raw in enumerate(raw_actions):
            if not isinstance(raw, dict):
                return self._compensation_error_response(
                    kind, corr_id, 400, "invalid_argument", "action must be an object"
                )
            action_id = raw.get("actionId")
            target_child_id = raw.get("targetChildId")
            if not isinstance(action_id, str) or not isinstance(target_child_id, str):
                return self._compensation_error_response(
                    kind,
                    corr_id,
                    400,
                    "invalid_argument",
                    "actionId and targetChildId are required",
                )
            if action_id in seen:
                return self._compensation_error_response(
                    kind,
                    corr_id,
                    400,
                    "invalid_compensation_plan",
                    "action ids must be unique within a run",
                )
            seen.add(action_id)
            order = (
                len(raw_actions) - index - 1
                if raw.get("order") is None
                else raw.get("order")
            )
            group = raw.get("group")
            if (
                not action_id
                or len(action_id.encode("utf-8")) > COMPENSATION_ACTION_ID_MAX_BYTES
                or not target_child_id
                or len(target_child_id.encode("utf-8"))
                > COMPENSATION_TARGET_CHILD_ID_MAX_BYTES
                or "\x00" in action_id
                or "\x00" in target_child_id
                or isinstance(order, bool)
                or not isinstance(order, int)
                or order < 0
                or order > COMPENSATION_MAX_ORDER
                or (
                    group is not None
                    and (
                        not isinstance(group, str)
                        or len(group.encode("utf-8")) > COMPENSATION_GROUP_MAX_BYTES
                        or "\x00" in group
                    )
                )
            ):
                return self._compensation_error_response(
                    kind, corr_id, 400, "invalid_argument", "invalid action"
                )
            action: dict[str, Any] = {
                "actionId": action_id,
                "targetChildId": target_child_id,
                "compensationChildId": compensation_child_id(run_id, action_id),
                "declarationIndex": index,
                "order": order,
                "state": "not_started",
                "started": False,
                "reports": [],
            }
            if isinstance(group, str) and group:
                action["group"] = group
            actions.append(action)

        intent = self._compensation_intent(
            data.get("recordVersion"), original_failure, actions
        )
        existing = self._compensations.get(run_id)
        if existing is not None:
            if existing.get("version") != COMPENSATION_RECORD_VERSION:
                return self._compensation_error_response(
                    kind,
                    corr_id,
                    400,
                    "unsupported_compensation_version",
                    "unsupported compensation record version",
                    existing,
                )
            if existing.get("intentDigest") != intent:
                return self._compensation_error_response(
                    kind,
                    corr_id,
                    409,
                    "compensation_plan_conflict",
                    "a different compensation plan was already declared",
                    existing,
                )
            return _make_response(
                kind,
                corr_id,
                200,
                {
                    "compensation": self._compensation_clone(existing),
                    "promise": self._promise_to_wire(self._promises[run_id]),
                    "created": False,
                },
            )
        if not actions:
            return self._compensation_error_response(
                kind,
                corr_id,
                400,
                "invalid_compensation_plan",
                "a compensation plan requires at least one action",
            )
        if root["state"] != "pending":
            return self._compensation_error_response(
                kind,
                corr_id,
                409,
                "run_not_pending",
                "compensation requires a pending run",
            )
        lease_error = self._require_compensation_lease(data, kind, corr_id)
        if lease_error is not None:
            return lease_error
        now = self._clock.now_ms()
        record: dict[str, Any] = {
            "version": COMPENSATION_RECORD_VERSION,
            "id": run_id,
            "phase": "declared",
            "originalFailure": original_failure,
            "actions": actions,
            "interventions": [],
            "intentDigest": intent,
            "createdAt": now,
            "updatedAt": now,
            "rootState": root["state"],
        }
        self._compensations[run_id] = record
        return _make_response(
            kind,
            corr_id,
            200,
            {
                "compensation": self._compensation_clone(record),
                "promise": self._promise_to_wire(root),
                "created": True,
            },
        )

    async def _handle_compensation_report_action(
        self, corr_id: str, data: dict[str, Any]
    ) -> ResponseEnvelope:
        kind = "compensation.action_report"
        run_id = data.get("id")
        action_id = data.get("actionId")
        if not isinstance(run_id, str) or not isinstance(action_id, str):
            return self._compensation_error_response(
                kind,
                corr_id,
                400,
                "invalid_argument",
                "id and actionId are required",
            )
        stored = self._compensations.get(run_id)
        if stored is None:
            return self._compensation_error_response(
                kind, corr_id, 404, "not_found", "compensation not found"
            )
        if stored.get("version") != COMPENSATION_RECORD_VERSION:
            return self._compensation_error_response(
                kind,
                corr_id,
                400,
                "unsupported_compensation_version",
                "unsupported compensation record version",
                stored,
            )
        index = next(
            (
                i
                for i, action in enumerate(stored.get("actions") or [])
                if action.get("actionId") == action_id
            ),
            -1,
        )
        if index < 0:
            return self._compensation_error_response(
                kind,
                corr_id,
                404,
                "compensation_action_not_found",
                "compensation action not found",
                stored,
            )
        incoming = data.get("outcome")
        if incoming is not None and incoming not in (
            "completed",
            "failed",
            "unknown",
        ):
            return self._compensation_error_response(
                kind,
                corr_id,
                400,
                "invalid_argument",
                "unknown compensation action outcome",
                stored,
            )
        existing_outcome = stored["actions"][index].get("outcome")
        authorized_unknown = (
            stored.get("outcome") is None
            and stored.get("phase") != "interrupted"
            and self._worker_may_settle_unknown(stored, stored["actions"][index])
        )
        reopen_unknown = False
        if existing_outcome is not None:
            if incoming == existing_outcome:
                if incoming == "unknown" and authorized_unknown:
                    reopen_unknown = True
                else:
                    return _make_response(
                        kind,
                        corr_id,
                        200,
                        {
                            "compensation": self._compensation_clone(stored),
                            "promise": self._promise_to_wire(self._promises[run_id]),
                        },
                    )
            elif (
                existing_outcome == "unknown"
                and authorized_unknown
                and incoming in ("completed", "failed")
            ):
                pass
            else:
                closed = (
                    stored.get("outcome") is not None
                    or stored.get("phase") == "interrupted"
                )
                return self._compensation_error_response(
                    kind,
                    corr_id,
                    409,
                    "compensation_closed"
                    if closed
                    else "compensation_action_outcome_conflict",
                    "compensation is terminal"
                    if closed
                    else "action already has a different outcome",
                    stored,
                )
        if stored.get("outcome") is not None or stored.get("phase") == "interrupted":
            return self._compensation_error_response(
                kind,
                corr_id,
                409,
                "compensation_closed",
                "compensation is terminal",
                stored,
            )
        lease_error = self._require_compensation_lease(data, kind, corr_id)
        if lease_error is not None:
            return lease_error

        now = self._clock.now_ms()
        record = self._compensation_clone(stored)
        action = record["actions"][index]
        action["started"] = True
        if incoming is None:
            action["state"] = "in_progress"
            action["reportedAt"] = now
            wait_id = data.get("externalWaitId")
            wait_reason = data.get("waitReason")
            action["externalWaitId"] = (
                wait_id if isinstance(wait_id, str) and wait_id else None
            )
            action["waitReason"] = (
                wait_reason if isinstance(wait_reason, str) and wait_reason else None
            )
            record["blockingActionId"] = action_id
            record["externalWaitId"] = action["externalWaitId"]
            record["waitReason"] = action["waitReason"]
            record["phase"] = (
                "waiting" if action["externalWaitId"] is not None else "running"
            )
            record["updatedAt"] = now
            self._compensations[run_id] = record
            return _make_response(
                kind,
                corr_id,
                200,
                {
                    "compensation": self._compensation_clone(record),
                    "promise": self._promise_to_wire(self._promises[run_id]),
                },
            )

        failure = self._local_failure(data.get("failure"))
        evidence = data.get("evidence")
        evidence = evidence if isinstance(evidence, str) and evidence else None
        action["state"] = incoming
        action["outcome"] = incoming
        action["failure"] = failure
        action["evidence"] = evidence
        action["reportedAt"] = now
        report = {
            "outcome": incoming,
            "failure": failure,
            "pid": data.get("pid") if isinstance(data.get("pid"), str) else "",
            "version": data.get("version")
            if isinstance(data.get("version"), int)
            else 0,
            "reportedAt": now,
        }
        if evidence is not None:
            report["evidence"] = evidence
        action["reports"] = [*(action.get("reports") or []), report]
        wait_id = data.get("externalWaitId")
        wait_id = wait_id if incoming == "unknown" and isinstance(wait_id, str) else None
        wait_reason = data.get("waitReason")
        action["externalWaitId"] = wait_id or None
        action["waitReason"] = (
            wait_reason if wait_id and isinstance(wait_reason, str) else None
        ) or None
        if record.get("blockingActionId") == action_id:
            record.pop("externalWaitId", None)
            record.pop("waitReason", None)
        record["blockingActionId"] = action_id
        allowed = data.get("allowedResolutions")
        allowed = (
            [entry for entry in allowed if isinstance(entry, str)]
            if isinstance(allowed, list)
            else []
        )
        if allowed:
            action["allowedResolutions"] = allowed
        self._recompute_compensation(record, allowed, now)
        if reopen_unknown:
            self._open_intervention(
                record,
                action_id,
                failure,
                evidence,
                action.get("allowedResolutions") or allowed,
                None,
                now,
            )
            record["phase"] = "needs_intervention"
            record["outcome"] = None
            record["terminalAt"] = None
            record["blockingActionId"] = action_id
        self._compensations[run_id] = record
        return _make_response(
            kind,
            corr_id,
            200,
            {
                "compensation": self._compensation_clone(record),
                "promise": self._promise_to_wire(self._promises[run_id]),
            },
        )

    async def _handle_compensation_open_intervention(
        self, corr_id: str, data: dict[str, Any]
    ) -> ResponseEnvelope:
        kind = "compensation.intervention_open"
        run_id = data.get("id")
        action_id = data.get("actionId")
        if not isinstance(run_id, str) or not isinstance(action_id, str):
            return self._compensation_error_response(
                kind,
                corr_id,
                400,
                "invalid_argument",
                "id and actionId are required",
            )
        stored = self._compensations.get(run_id)
        if stored is None:
            return self._compensation_error_response(
                kind, corr_id, 404, "not_found", "compensation not found"
            )
        if stored.get("version") != COMPENSATION_RECORD_VERSION:
            return self._compensation_error_response(
                kind,
                corr_id,
                400,
                "unsupported_compensation_version",
                "unsupported compensation record version",
                stored,
            )
        action = next(
            (
                entry
                for entry in stored.get("actions") or []
                if entry.get("actionId") == action_id
            ),
            None,
        )
        if action is None:
            return self._compensation_error_response(
                kind,
                corr_id,
                404,
                "compensation_action_not_found",
                "compensation action not found",
                stored,
            )
        failure = self._local_failure(data.get("failure"))
        evidence = data.get("evidence")
        evidence = evidence if isinstance(evidence, str) and evidence else None
        wait_id = data.get("externalWaitId")
        wait_id = wait_id if isinstance(wait_id, str) and wait_id else None
        allowed = data.get("allowedResolutions")
        allowed = (
            [entry for entry in allowed if isinstance(entry, str)]
            if isinstance(allowed, list)
            else []
        )
        digest = self._compensation_intervention_digest(
            action_id,
            failure,
            evidence,
            allowed or self._default_allowed_resolutions(),
            wait_id,
        )
        existing = stored.get("intervention")
        if isinstance(existing, dict) and existing.get("status") == "open":
            if existing.get("intentDigest") == digest:
                return _make_response(
                    kind,
                    corr_id,
                    200,
                    {
                        "compensation": self._compensation_clone(stored),
                        "promise": self._promise_to_wire(self._promises[run_id]),
                    },
                )
            return self._compensation_error_response(
                kind,
                corr_id,
                409,
                "intervention_conflict",
                "compensation already has a different intervention",
                stored,
            )
        if stored.get("outcome") is not None or stored.get("phase") == "interrupted":
            return self._compensation_error_response(
                kind,
                corr_id,
                409,
                "compensation_closed",
                "compensation is terminal",
                stored,
            )
        lease_error = self._require_compensation_lease(data, kind, corr_id)
        if lease_error is not None:
            return lease_error
        now = self._clock.now_ms()
        record = self._compensation_clone(stored)
        target = next(
            entry for entry in record["actions"] if entry.get("actionId") == action_id
        )
        if target.get("state") == "not_started":
            target["state"] = "in_progress"
            target["started"] = True
        record["phase"] = "needs_intervention"
        record["blockingActionId"] = action_id
        effective = allowed or self._default_allowed_resolutions()
        target["allowedResolutions"] = list(effective)
        if wait_id is not None:
            target["externalWaitId"] = wait_id
        if target.get("externalWaitId") is not None:
            record["externalWaitId"] = target["externalWaitId"]
            record["waitReason"] = target.get("waitReason")
        else:
            record.pop("externalWaitId", None)
            record.pop("waitReason", None)
        self._open_intervention(
            record, action_id, failure, evidence, allowed, wait_id, now
        )
        record["updatedAt"] = now
        self._compensations[run_id] = record
        return _make_response(
            kind,
            corr_id,
            200,
            {
                "compensation": self._compensation_clone(record),
                "promise": self._promise_to_wire(self._promises[run_id]),
            },
        )

    async def _handle_compensation_resolve(
        self, corr_id: str, data: dict[str, Any]
    ) -> ResponseEnvelope:
        kind = "compensation.resolve"
        run_id = data.get("id")
        action_id = data.get("actionId")
        resolution = data.get("resolution")
        if (
            not isinstance(run_id, str)
            or not isinstance(action_id, str)
            or not isinstance(resolution, str)
        ):
            return self._compensation_error_response(
                kind,
                corr_id,
                400,
                "invalid_argument",
                "id, actionId, and resolution are required",
            )
        stored = self._compensations.get(run_id)
        if stored is None:
            return self._compensation_error_response(
                kind, corr_id, 404, "not_found", "compensation not found"
            )
        if stored.get("version") != COMPENSATION_RECORD_VERSION:
            return self._compensation_error_response(
                kind,
                corr_id,
                400,
                "unsupported_compensation_version",
                "unsupported compensation record version",
                stored,
            )
        raw_outcome = data.get("actionOutcome")
        if raw_outcome is not None and raw_outcome not in ("completed", "failed"):
            return self._compensation_error_response(
                kind,
                corr_id,
                400,
                "invalid_resolution",
                "actionOutcome must be completed or failed",
                stored,
            )
        evidence = data.get("evidence")
        evidence = evidence if isinstance(evidence, str) and evidence else None
        digest = self._compensation_resolution_digest(
            action_id, resolution, evidence, raw_outcome
        )
        retained = [
            *(stored.get("interventions") or []),
            *(
                [stored["intervention"]]
                if isinstance(stored.get("intervention"), dict)
                else []
            ),
        ]
        if any(
            entry.get("status") == "resolved"
            and entry.get("resolutionDigest") == digest
            for entry in retained
        ):
            return _make_response(
                kind,
                corr_id,
                200,
                {
                    "compensation": self._compensation_clone(stored),
                    "promise": self._promise_to_wire(self._promises[run_id]),
                },
            )
        terminal_failed = (
            stored.get("outcome") == "compensation_failed"
            and stored.get("phase") != "interrupted"
        )
        if (
            (stored.get("outcome") is not None and not terminal_failed)
            or stored.get("phase") == "interrupted"
            or (terminal_failed and resolution == "retry")
        ):
            return self._compensation_error_response(
                kind,
                corr_id,
                409,
                "compensation_closed",
                "compensation is terminal",
                stored,
            )
        intervention = stored.get("intervention")
        if not isinstance(intervention, dict):
            return self._compensation_error_response(
                kind,
                corr_id,
                409,
                "intervention_conflict",
                "compensation has no intervention",
                stored,
            )
        if intervention.get("actionId") != action_id:
            return self._compensation_error_response(
                kind,
                corr_id,
                409,
                "intervention_conflict",
                "intervention belongs to a different action",
                stored,
            )
        if intervention.get("status") == "resolved":
            return self._compensation_error_response(
                kind,
                corr_id,
                409,
                "resolution_conflict",
                "intervention was already resolved differently",
                stored,
            )
        label_outcome = (
            "completed"
            if resolution == "mark_completed"
            else "failed"
            if resolution == "mark_failed"
            else None
        )
        allowed = intervention.get("allowedResolutions") or []
        if resolution not in allowed and not (
            terminal_failed and label_outcome is not None
        ):
            return self._compensation_error_response(
                kind,
                corr_id,
                400,
                "invalid_resolution",
                "resolution is not allowed for this intervention",
                stored,
            )
        index = next(
            (
                i
                for i, entry in enumerate(stored.get("actions") or [])
                if entry.get("actionId") == action_id
            ),
            -1,
        )
        if index < 0:
            return self._compensation_error_response(
                kind,
                corr_id,
                404,
                "compensation_action_not_found",
                "compensation action not found",
                stored,
            )
        action = stored["actions"][index]
        settled = action.get("state") in ("completed", "failed")
        if terminal_failed:
            effective_outcome = action.get("state") if settled else raw_outcome
            if effective_outcome is None:
                return self._compensation_error_response(
                    kind,
                    corr_id,
                    409,
                    "compensation_closed",
                    "compensation is terminal",
                    stored,
                )
            if (label_outcome is not None and label_outcome != effective_outcome) or (
                raw_outcome is not None and raw_outcome != effective_outcome
            ):
                return self._compensation_error_response(
                    kind,
                    corr_id,
                    409,
                    "resolution_conflict",
                    "a settled action outcome cannot be changed by resolution",
                    stored,
                )
        elif (
            raw_outcome is not None
            and action.get("state") != "unknown"
            and action.get("outcome") != raw_outcome
        ):
            return self._compensation_error_response(
                kind,
                corr_id,
                409,
                "resolution_conflict",
                "a settled action outcome cannot be changed by resolution",
                stored,
            )

        now = self._clock.now_ms()
        record = self._compensation_clone(stored)
        next_intervention = record["intervention"]
        next_intervention["status"] = "resolved"
        next_intervention["resolution"] = resolution
        next_intervention["resolutionEvidence"] = evidence
        next_intervention["resolvedAt"] = now
        next_intervention["resolutionDigest"] = digest
        self._sync_intervention_history(record, next_intervention)
        record_action = record["actions"][index]
        if raw_outcome is not None and not settled:
            record_action["started"] = True
            record_action["state"] = raw_outcome
            record_action["outcome"] = raw_outcome
            record_action["reportedAt"] = now
            report = {
                "outcome": raw_outcome,
                "failure": action.get("failure") or {"value": {}},
                "pid": "",
                "version": 0,
                "reportedAt": now,
            }
            if evidence is not None:
                report["evidence"] = evidence
            record_action["reports"] = [
                *(record_action.get("reports") or []),
                report,
            ]
        if terminal_failed:
            failed = next(
                (
                    entry
                    for entry in record["actions"]
                    if entry.get("state") == "failed"
                ),
                None,
            )
            record["blockingActionId"] = (
                failed["actionId"]
                if failed is not None
                else record.get("blockingActionId")
            )
            record["updatedAt"] = now
            self._settle_root_for_compensation(record, now)
        else:
            self._recompute_compensation(record, [], now)
        self._compensations[run_id] = record
        return _make_response(
            kind,
            corr_id,
            200,
            {
                "compensation": self._compensation_clone(record),
                "promise": self._promise_to_wire(self._promises[run_id]),
            },
        )

    async def _handle_compensation_get(
        self, corr_id: str, data: dict[str, Any]
    ) -> ResponseEnvelope:
        kind = "compensation.get"
        run_id = data.get("id", "")
        record = self._compensations.get(run_id)
        if record is None:
            return self._compensation_error_response(
                kind, corr_id, 404, "not_found", "compensation not found"
            )
        if record.get("version") != COMPENSATION_RECORD_VERSION:
            return self._compensation_error_response(
                kind,
                corr_id,
                400,
                "unsupported_compensation_version",
                "unsupported compensation record version",
                record,
            )
        root = self._promises.get(run_id)
        if root is None:
            return self._compensation_error_response(
                kind, corr_id, 404, "not_found", "run not found"
            )
        return _make_response(
            kind,
            corr_id,
            200,
            {
                "compensation": self._compensation_clone(record),
                "promise": self._promise_to_wire(root),
            },
        )

    async def _handle_run_inspect(
        self, corr_id: str, data: dict[str, Any]
    ) -> ResponseEnvelope:
        kind = "run.inspect"
        run_id = data.get("id", "")
        root = self._promises.get(run_id)
        if root is None:
            return _error(kind, corr_id, 404, "run not found")
        now = self._clock.now_ms()
        record = self._compensations.get(run_id)
        reason: dict[str, Any]
        if record is not None:
            if record.get("phase") == "interrupted":
                reason = {
                    "kind": "interrupted",
                    "action": "reconcile_effect",
                    "authority": "unknown",
                    "detail": "Compensation was interrupted before every effect was known.",
                    "state": "interrupted",
                }
            elif record.get("outcome") is not None:
                intervention = record.get("intervention")
                if (
                    record.get("phase") == "compensation_failed"
                    and isinstance(intervention, dict)
                    and intervention.get("status") == "open"
                ):
                    reason = {
                        "kind": "needs_intervention",
                        "action": "resolve_intervention",
                        "authority": "authoritative",
                        "detail": "A compensation action failed and needs acknowledgement.",
                        "state": record.get("phase"),
                        "outcome": record.get("outcome"),
                    }
                else:
                    reason = {
                        "kind": "terminal",
                        "action": "none",
                        "authority": "authoritative",
                        "detail": "The compensation record is terminal.",
                        "state": record.get("phase"),
                        "outcome": record.get("outcome"),
                    }
            elif record.get("phase") == "needs_intervention":
                reason = {
                    "kind": "needs_intervention",
                    "action": "resolve_intervention",
                    "authority": "authoritative",
                    "detail": "A compensation action is waiting for an operator resolution.",
                    "state": record.get("phase"),
                }
            elif record.get("phase") == "waiting":
                reason = {
                    "kind": "approval",
                    "action": "settle_approval",
                    "authority": "authoritative",
                    "detail": "A compensation action is waiting on an external wait.",
                    "state": record.get("phase"),
                }
                if record.get("externalWaitId") is not None:
                    reason["waitId"] = record.get("externalWaitId")
            else:
                reason = {
                    "kind": "unknown",
                    "action": "inspect_run",
                    "authority": "observed",
                    "detail": "The compensation record is open.",
                    "state": record.get("phase"),
                }
        else:
            reason = {
                "kind": "terminal" if root["state"] != "pending" else "unknown",
                "action": "none" if root["state"] != "pending" else "inspect_run",
                "authority": "authoritative"
                if root["state"] != "pending"
                else "unknown",
                "detail": "No compensation record exists for this run.",
            }
        if record is not None:
            blocking_id = record.get("blockingActionId")
            blocking_action = next(
                (
                    action
                    for action in record.get("actions") or []
                    if action.get("actionId") == blocking_id
                ),
                None,
            )
            if blocking_action is not None:
                reason["childId"] = blocking_action.get("targetChildId")
                reason["function"] = blocking_action.get("compensationChildId")
        response_data: dict[str, Any] = {
            "root": {
                "id": run_id,
                "state": root["state"],
                "function": (root.get("tags") or {}).get("workflow:fn"),
                "createdAt": root.get("createdAt", 0),
                "timeoutAt": root.get("timeoutAt", 0),
                "value": "",
            },
            "observedAt": now,
            "reason": reason,
            "observations": {
                "children": [],
                "timers": [],
                "waits": [],
                "inflight": [],
                "taskState": (self._tasks.get(run_id) or {}).get("state"),
            },
            "missingEvidence": [],
            "truncated": False,
        }
        if record is not None:
            response_data["compensation"] = self._compensation_clone(record)
        return _make_response(kind, corr_id, 200, response_data)

    _dispatch: dict[str, Any] = {
        "engine.info": _handle_engine_info,
        "object.invoke": _handle_object_invoke,
        "object.get": _handle_object_get,
        "object.commit": _handle_object_commit,
        "object.turn": _handle_object_turn,
        "object.turn.commit": _handle_object_turn_commit,
        "compensation.begin": _handle_compensation_begin,
        "compensation.action_report": _handle_compensation_report_action,
        "compensation.intervention_open": _handle_compensation_open_intervention,
        "compensation.resolve": _handle_compensation_resolve,
        "compensation.get": _handle_compensation_get,
        "run.inspect": _handle_run_inspect,
        "promise.get": _handle_promise_get,
        "promise.search": _handle_promise_search,
        "promise.create": _handle_promise_create,
        "promise.settle": _handle_promise_settle,
        "promise.register_listener": _handle_promise_register_listener,
        "promise.register_callback": _handle_promise_register_callback,
        "task.get": _handle_task_get,
        "task.acquire": _handle_task_acquire,
        "task.release": _handle_task_release,
        "task.fulfill": _handle_task_fulfill,
        "task.suspend": _handle_task_suspend,
        "task.heartbeat": _handle_task_heartbeat,
        "task.create": _handle_task_create,
        "worker.announce": _handle_worker_announce,
        "schedule.create": _handle_schedule_create,
        "schedule.get": _handle_schedule_get,
        "schedule.delete": _handle_schedule_delete,
    }
