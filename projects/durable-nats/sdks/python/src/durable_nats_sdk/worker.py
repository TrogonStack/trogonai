"""Worker: subscribes to the group NATS subject and executes durable tasks.

On each `execute` message the worker:
1. Calls `task.acquire` to claim the task.
2. Starts a heartbeat loop to renew the lease.
3. Fetches the promise to get the encoded param.
4. Decodes param -> calls the registered function (plain or generator).
5. On success: `task.fulfill` with the encoded result.
6. On retriable exception: waits the retry delay, then `task.release` (the
   server re-delivers; the worker-local application failure count survives
   redeliveries in this process and resets when a replacement worker takes
   over).
7. On exhausted retries: `task.fulfill` with rejection.
8. On a server fault or network failure: `task.release` without counting an
   attempt.

Generator functions are driven by the coroutine engine in `durable.py`
which handles nested `ctx.lfi.run(...)` / `ctx.lfc.run(...)` calls with
deterministic replay.
"""

from __future__ import annotations
from durable_nats_sdk.context import Context
from durable_nats_sdk.network import new_corr_id
import uuid

import asyncio
import inspect
import json
import logging
import math
import random
import time
from collections.abc import Callable, Iterable, Mapping
from dataclasses import dataclass, field
from enum import StrEnum
from typing import Any, Literal

from durable_nats_sdk.cancellation import (
    CancelCleanup,
    CancelEffect,
    CancellationNotice,
    Cancellations,
    CancellationState,
)
from durable_nats_sdk.compensation import CompensationRunResult
from durable_nats_sdk.codec import (
    NO_VALUE,
    Codec,
    JsonCodec,
    ProtectedCodec,
    decode_with_context,
    encode_with_context,
    failure_with_context,
)
from durable_nats_sdk.durable import (
    CoroutineEngine,
    TaskLease,
    _promise_create,
    _promise_get,
    _settle_promise,
    interrupted_value,
)
from durable_nats_sdk.errors import (
    PAYLOAD_TOO_LARGE_CODE,
    RETRY_POLICY_MISMATCH_CODE,
    AttemptSuspendedError,
    CompensationOpenError,
    EngineDiscoveryError,
    EngineIncompatibleError,
    EngineUnavailableError,
    KeyNotFound,
    NondeterminismError,
    ParentCanceledError,
    PayloadTooLargeError,
    ProtectionError,
    RetryPolicyMismatchError,
    RunCanceledError,
    StoreUnavailableError,
    SuspendRefusedError,
    UnsupportedEnvelope,
)
from durable_nats_sdk.events import (
    DEFAULT_EVENT_QUEUE_CAPACITY,
    DEFAULT_EVENT_SHUTDOWN_TIMEOUT_SECS,
    SUSPENSION_TRACKING_CAPACITY,
    EventDispatcher,
    HandlerAdmitted,
    HandlerFinished,
    HandlerOutcome,
    OperationalEventObserver,
    OperationalEventStats,
    OwnershipLossReason,
    OwnershipLost,
    ReplayPerformed,
    ReplayTracker,
    SuspensionTracker,
    WaitLatency,
)
from durable_nats_sdk.journal import (
    ERROR_HEADER,
    FN_TAG,
    INFLIGHT_MARKER,
    INTERRUPTED,
    MARKER_TAG,
    RESERVED_PREFIX,
)
from durable_nats_sdk.network import (
    MalformedReplyError,
    Network,
    ServerError,
    UnknownReplyError,
    discover_engine,
    is_ambiguous_reply,
    is_fencing_conflict,
    is_infrastructure_error,
    is_retry_policy_mismatch,
    is_version_mismatch,
    retry_policy_mismatch_ids,
    versioned_queue_group,
    versioned_worker_subject,
    worker_address,
    worker_subject,
)
from durable_nats_sdk.protection import PayloadProtection
from durable_nats_sdk.retry import (
    DEFAULT_RETRY,
    FailedAttempts,
    RetryAttemptScope,
    RetryPolicy,
    classify_retry_failure,
    retry_after_ms,
    retry_policy_id,
)
from durable_nats_sdk.wire import (
    ENGINE_INFO_CAPABILITY,
    FUNCTION_VERSION_TAG,
    MAX_WORKER_DECLARATION_PAIRS,
    PYTHON_SDK_VERSION,
    RETRY_ACCOUNTING_CAPABILITY,
    TASK_VERSION_ADMISSION_CAPABILITY,
    TASK_VERSION_ROUTING_CAPABILITY,
    VERSION,
    EngineInfo,
    Envelope,
    ExecuteMsg,
    Head,
    PromiseSettleData,
    TaskAcquireData,
    TaskReleaseData,
    TaskRetryDecision,
    Value,
    WorkerFunction,
    normalize_function_version,
    split_function_reference,
)

logger = logging.getLogger(__name__)

# Task lease TTL in milliseconds this worker requests when acquiring a
# task; independent of the server's retry interval
_TASK_TTL_MS = 30_000

# Readiness probes reuse the heartbeat cadence at most. A probe runs only on a
# readiness() call, only when no request signal arrived within this window.
_READINESS_PROBE_INTERVAL_SECS = (_TASK_TTL_MS / 2) / 1000.0
_READINESS_PROBE_TIMEOUT_SECS = 5.0
_RESUBSCRIBE_DELAY_SECS = 0.1
_RESUBSCRIBE_MAX_DELAY_SECS = 5.0
# Per-task retry scopes are telemetry mirrors. The bound matches
# FailedAttempts; the oldest entry is evicted first.
_RETRY_SCOPE_CAPACITY = 10_000
# Version-mismatch refusals are logged once per delivery identity. The bound
# keeps that memory bounded under traffic; oldest entries are evicted first.
_VERSION_MISMATCH_LOG_CAPACITY = 10_000

# Operation names are bounded so outage accounting cannot grow with traffic.
_OUTAGE_OPERATIONS = frozenset(
    {
        "engine.info",
        "promise.get",
        "promise.search",
        "promise.create",
        "promise.settle",
        "promise.register_callback",
        "promise.register_listener",
        "task.get",
        "task.create",
        "task.acquire",
        "task.release",
        "task.heartbeat",
        "task.fulfill",
        "task.suspend",
        "task.fence",
        "task.halt",
        "task.continue",
        "schedule.get",
        "schedule.create",
        "schedule.delete",
        "cancel.request",
        "cancel.get",
        "cancel.ack",
        "cancel.reconcile",
    }
)


class _CleanupHookTimedOut(Exception):
    pass


def _consume_task_result(task: asyncio.Task[Any]) -> None:
    if not task.cancelled():
        task.exception()


def _bounded_operation(kind: str) -> str:
    return kind if kind in _OUTAGE_OPERATIONS else "other"


def _payload_too_large_failure(
    error: PayloadTooLargeError, codec: Codec, promise_id: str | None = None
) -> Value:
    """Build the small terminal failure a worker settles instead of a value."""
    payload = {
        "code": PAYLOAD_TOO_LARGE_CODE,
        "message": (f"{error.operation} exceeded the {error.limit_kind} payload limit"),
        "operation": error.operation,
        "size": error.size,
        "limit": error.limit,
        "limitKind": error.limit_kind,
    }
    if getattr(codec, "protected", False):
        return failure_with_context(
            codec,
            {
                "name": "PayloadTooLarge",
                "message": payload["message"],
                "detail": payload,
            },
            error_kind=PAYLOAD_TOO_LARGE_CODE,
            promise_id=promise_id,
            field="value",
        )
    encoded = codec.encode(payload)
    return encoded.model_copy(
        update={"headers": {ERROR_HEADER: PAYLOAD_TOO_LARGE_CODE}}
    )


def _is_payload_too_large_failure(value: Value) -> bool:
    return (value.headers or {}).get(ERROR_HEADER) == PAYLOAD_TOO_LARGE_CODE


def _next_request_action(operation: str) -> str:
    if operation == "engine.info":
        return "retry on the next readiness check"
    if operation == "task.heartbeat":
        return "keep lease renewal on the TTL cadence"
    if operation.startswith("task."):
        return "leave the task for lease expiry and redelivery"
    return "retry on the next request"


def _probe_delay(interval: float) -> float:
    if interval <= 0:
        return 0.0
    return random.uniform(interval, interval * 2)


def _failure_reason(error: BaseException) -> str:
    """Map a transport failure to a fixed, non-sensitive vocabulary."""
    if isinstance(error, (TimeoutError, asyncio.TimeoutError)):
        return "timeout"
    if isinstance(error, ConnectionRefusedError):
        return "connection_refused"
    if isinstance(error, ServerError):
        if error.status == 503:
            return "status_503"
        if error.status >= 500 or error.status == 0:
            return "status_5xx"
        return "other"
    if isinstance(error, MalformedReplyError):
        return "malformed_reply"
    if isinstance(error, ConnectionError):
        return "connection_error"
    return "other"


def _is_transport_failure(error: BaseException) -> bool:
    if is_infrastructure_error(error):
        return True
    cause = error.__cause__
    return cause is not None and is_infrastructure_error(cause)


def _log_request_failure(
    level: int,
    message: str,
    *args: Any,
    error: BaseException,
    exc_info: bool = False,
) -> None:
    """Keep per-failure detail at debug while an outage is in progress."""
    if _is_transport_failure(error):
        logger.debug(message, *args, exc_info=exc_info)
    else:
        logger.log(level, message, *args, exc_info=exc_info)


@dataclass(slots=True)
class _HandlerRun:
    dispatcher: EventDispatcher
    suspensions: SuspensionTracker
    replay: ReplayTracker
    outcome: HandlerOutcome | None = None
    ownership_loss_emitted: bool = False


@dataclass(slots=True)
class _EventState:
    dispatcher: EventDispatcher
    suspensions: SuspensionTracker


def _note_ownership_lost(
    run: _HandlerRun | None,
) -> None:
    if run is None:
        return
    if run.outcome is None:
        run.outcome = HandlerOutcome.LOST_OWNERSHIP
    if run.ownership_loss_emitted:
        return
    run.ownership_loss_emitted = True
    run.dispatcher.emit(OwnershipLost(OwnershipLossReason.FENCING_CONFLICT))


@dataclass
class _TransportOutage:
    """Bounded accounting for one transport outage."""

    started_at: float
    operation: str
    reason: str
    failures: dict[str, int] = field(default_factory=dict)

    def record(self, operation: str, reason: str) -> None:
        key = _bounded_operation(operation)
        self.failures[key] = self.failures.get(key, 0) + 1
        self.reason = reason

    def summary(self, now: float) -> str:
        duration_ms = max(0, int((now - self.started_at) * 1000))
        counts = ",".join(
            f"{name}:{self.failures[name]}" for name in sorted(self.failures)
        )
        return f"duration_ms={duration_ms} failures={counts or 'none'}"


PYTHON_WORKER_VERSION = PYTHON_SDK_VERSION
PYTHON_WORKER_REQUIRED_CAPABILITIES: frozenset[str] = frozenset()
PYTHON_WORKER_OPTIONAL_CAPABILITIES: frozenset[str] = frozenset(
    {ENGINE_INFO_CAPABILITY}
)


@dataclass(frozen=True)
class TaskDelivery:
    """Identity of one delivered execute message.

    A redelivery of the same attempt carries the same task id and version; a
    later attempt carries a higher version.
    """

    task_id: str
    version: int


@dataclass(frozen=True)
class WorkerStopResult:
    """Outcome of stopping a worker, including forced-drain uncertainty."""

    outcome: Literal["drained", "deadline"]
    unknown_outcome: bool = False
    active_deliveries: int = 0


class WorkerReadinessState(StrEnum):
    """The five lifecycle states a worker can report."""

    STARTUP = "startup"
    HEALTHY = "healthy"
    DEGRADED = "degraded"
    DRAINING = "draining"
    CLOSED = "closed"


class WorkerTransport(StrEnum):
    """The transport a degraded worker is missing."""

    DELIVERY = "delivery"
    REQUEST = "request"


class WorkerClosedReason(StrEnum):
    """Bounded terminal reasons for a closed worker."""

    STOPPED = "stopped"
    START_FAILED = "start_failed"
    ENGINE_INCOMPATIBLE = "engine_incompatible"
    CONNECTION_CLOSED = "connection_closed"


@dataclass(frozen=True)
class WorkerReadiness:
    """A point-in-time readiness snapshot.

    ``transport`` is set only for ``degraded`` and names the unavailable
    transport. ``reason`` is set only for ``closed`` and is a bounded value.
    """

    state: WorkerReadinessState
    transport: WorkerTransport | None = None
    reason: WorkerClosedReason | None = None

    @property
    def healthy(self) -> bool:
        return self.state is WorkerReadinessState.HEALTHY


class _ObservedNetwork(Network):
    """Delegates to the real network and reports request outcomes."""

    def __init__(
        self,
        inner: Network,
        observer: Callable[[bool, BaseException | None, str], None],
    ) -> None:
        self._inner = inner
        self._observer = observer

    @property
    def unobserved(self) -> Network:
        """The wrapped transport, for probes that account for themselves."""
        return self._inner

    async def send(self, envelope: Envelope) -> Any:
        try:
            response = await self._inner.send(envelope)
        except Exception as exc:
            self._observer(False, exc, envelope.kind)
            raise
        self._observer(True, None, envelope.kind)
        return response

    async def subscribe(self, subject: str, queue_group: str | None = None) -> Any:
        return await self._inner.subscribe(subject, queue_group)

    async def close(self) -> None:
        await self._inner.close()

    @property
    def delivery_state(self) -> str | None:
        return getattr(self._inner, "delivery_state", None)

    @property
    def clock(self) -> Any | None:
        """Expose a local backend's clock for deterministic timer tests."""
        return getattr(self._inner, "clock", None)

    def add_connection_listener(self, callback: Callable[[str], None]) -> None:
        add = getattr(self._inner, "add_connection_listener", None)
        if add is not None:
            add(callback)

    def _remove_connection_listener(self, callback: Callable[[str], None]) -> None:
        remove = getattr(self._inner, "_remove_connection_listener", None)
        if remove is not None:
            remove(callback)


async def _safe_unsubscribe(subscription: Any) -> None:
    try:
        await subscription.unsubscribe()
    except Exception:
        pass


def _make_envelope(kind: str, data: dict[str, Any]) -> Envelope:
    return Envelope(
        kind=kind,
        head=Head(**{"corrId": "", "version": VERSION, "workflow:origin": ""}),
        data=data,
    )


def _parse_func_ref(func_ref: str) -> tuple[str, str | None]:
    """Parse a function reference of the form ``name`` or ``name@version``."""
    return split_function_reference(func_ref)


@dataclass(frozen=True)
class WorkerSubscription:
    """One execute subscription the worker must hold before it is ready."""

    subject: str
    queue_group: str


class Worker:
    """Durable task executor.

    Register functions with `worker.register(name, fn)` then call
    `await worker.start()` to begin consuming messages.

    Registered functions have signature::

        def my_fn(ctx: Context, *args, **kwargs) -> Generator:
            result = yield ctx.lfi.run(child_fn, x)
            return result + 1

    or plain async / sync::

        async def my_fn(ctx: Context, *args, **kwargs) -> Any: ...
        def my_fn(ctx: Context, *args, **kwargs) -> Any: ...

    A plain registration serves the legacy function name. A versioned
    registration adds a deployment version token::

        worker.register("my_fn", legacy_fn)
        worker.register("my_fn", fn_v2, version="v2")

    ``name@version`` remains call-site sugar for a versioned function.
    """

    def __init__(
        self,
        network: Network,
        group: str,
        pid: str,
        dependencies: dict[str, Any] | None = None,
        max_concurrency: int | None = None,
        required_capabilities: Iterable[str] | None = None,
        optional_capabilities: Iterable[str] | None = None,
        event_observer: OperationalEventObserver | None = None,
        cleanup_timeout: float = 10.0,
        payload_protection: PayloadProtection | Mapping[str, Any] | None = None,
        codec: Codec | None = None,
    ) -> None:
        self._network = network
        self._group = group
        self._pid = pid
        if codec is not None and payload_protection is not None:
            raise ValueError("pass either codec or payload_protection, not both")
        if codec is None:
            if isinstance(payload_protection, Mapping):
                payload_protection = PayloadProtection.from_mapping(payload_protection)
            codec = (
                ProtectedCodec(group, payload_protection)
                if payload_protection is not None
                else JsonCodec()
            )
        self._codec = codec
        self._payload_protection = payload_protection
        # name -> {deployment version (None means legacy) -> Callable}
        self._registry: dict[str, dict[str | None, Callable[..., Any]]] = {}
        self._retry_policies: dict[tuple[str, str | None], RetryPolicy] = {}
        self._non_idempotent: set[tuple[str, str | None]] = set()
        self._running = False
        self._registration_closed = False
        self._generation = 0
        self._stop_event = asyncio.Event()
        self._held_deliveries: set[TaskDelivery] = set()
        self._parked_tasks: dict[str, str] = {}
        self._subscription: Any | None = None
        self._subscriptions: dict[tuple[str, str], Any] = {}
        self._announced = False
        self._version_mismatch_logged: dict[TaskDelivery, None] = {}
        self._active_tasks: set[asyncio.Task[None]] = set()
        self._queued_tasks: set[asyncio.Task[None]] = set()
        self._running_handlers = 0
        if max_concurrency is not None and max_concurrency < 1:
            raise ValueError("max_concurrency must be positive")
        if (
            isinstance(cleanup_timeout, bool)
            or not isinstance(cleanup_timeout, (int, float))
            or not math.isfinite(cleanup_timeout)
            or cleanup_timeout < 0
        ):
            raise ValueError("cleanup_timeout must be a finite non-negative number")
        self._cleanup_timeout = float(cleanup_timeout)
        self._admission = (
            asyncio.Semaphore(max_concurrency) if max_concurrency else None
        )
        self._failed_attempts = FailedAttempts()
        self._dependencies: dict[str, Any] = dependencies or {}
        self._required_capabilities = frozenset(required_capabilities or ())
        self._optional_capabilities = frozenset(optional_capabilities or ())
        self._engine_info: EngineInfo | None = None
        self._retry_accounting_available: bool | None = None
        self._retry_accounting_discovery: asyncio.Task[bool] | None = None
        self._retry_scopes: dict[str, RetryAttemptScope] = {}
        self._subscription_active = False
        self._has_subscribed_once = False
        self._delivery_lost = False
        self._delivery_closed = False
        self._engine_answered = False
        self._request_available: bool | None = None
        self._stop_requested = False
        self._closed_reason: WorkerClosedReason | None = None
        self._last_request_signal_at: float | None = None
        self._last_probe_at: float | None = None
        self._probe_lock: asyncio.Lock | None = None
        self._connection_listener_registered = False
        self._drain_finalizer: asyncio.Task[None] | None = None
        self._unsubscribe_tasks: set[asyncio.Task[None]] = set()
        self._stop_in_progress = False
        self._owns_connection = False
        self._connection_owner: Any | None = None
        self._network_closed = False
        self._request_outage: _TransportOutage | None = None
        self._delivery_outage: _TransportOutage | None = None
        self._resubscribe_attempt = 0
        self._next_probe_at: float | None = None
        self._clock: Callable[[], float] = time.monotonic
        self._event_observer = event_observer
        self._event_state: _EventState | None = None
        self._network = _ObservedNetwork(network, self._observe_request)

    @property
    def engine_info(self) -> EngineInfo | None:
        """The last discovery response, or None when discovery was not used."""
        return self._engine_info

    @property
    def cleanup_timeout(self) -> float:
        """The cancellation cleanup hook bound in seconds."""
        return self._cleanup_timeout

    def event_stats(self) -> OperationalEventStats:
        """Return process-local observer drop and failure counters."""
        if self._event_state is None:
            return OperationalEventStats()
        return self._event_state.dispatcher.stats()

    def _start_event_dispatcher(self) -> None:
        if self._event_observer is None:
            self._event_state = None
            return
        if self._event_state is not None:
            self._event_state.dispatcher.close(DEFAULT_EVENT_SHUTDOWN_TIMEOUT_SECS)
        self._event_state = _EventState(
            dispatcher=EventDispatcher(
                self._event_observer, DEFAULT_EVENT_QUEUE_CAPACITY
            ),
            suspensions=SuspensionTracker(SUSPENSION_TRACKING_CAPACITY),
        )

    def _close_event_dispatcher(self) -> None:
        if self._event_state is not None:
            self._event_state.dispatcher.close(DEFAULT_EVENT_SHUTDOWN_TIMEOUT_SECS)
            self._event_state.suspensions.clear()

    def _begin_handler(
        self, state: _EventState, task_id: str, version: int
    ) -> _HandlerRun:
        state.dispatcher.emit(HandlerAdmitted())
        run = _HandlerRun(
            dispatcher=state.dispatcher,
            suspensions=state.suspensions,
            replay=ReplayTracker(),
        )
        suspended_at = state.suspensions.take(task_id, version)
        if suspended_at is not None:
            wait_ms = max(0, int((self._clock() - suspended_at) * 1000))
            state.dispatcher.emit(WaitLatency(wait_ms))
        return run

    def _finish_handler(self, run: _HandlerRun) -> None:
        dispatcher = run.dispatcher
        if run.replay.replayed_steps > 0 or not run.replay.matched:
            dispatcher.emit(
                ReplayPerformed(run.replay.replayed_steps, run.replay.matched)
            )
        dispatcher.emit(HandlerFinished(run.outcome or HandlerOutcome.ABANDONED))

    async def readiness(self) -> WorkerReadiness:
        """Return the worker's current readiness.

        The answer comes from the subscription lifecycle, the NATS connection
        callbacks, and request results. When the worker is subscribed and the
        last request signal is older than the heartbeat cadence, a bounded
        ``engine.info`` probe refreshes the request-transport signal. Probes
        never run more often than one per heartbeat interval.
        """
        if self._closed_reason is None and not self._stop_requested:
            await self._maybe_probe_request_transport()
        return self._readiness_snapshot()

    def _readiness_snapshot(self) -> WorkerReadiness:
        if self._closed_reason is not None:
            return WorkerReadiness(
                WorkerReadinessState.CLOSED, reason=self._closed_reason
            )
        if self._stop_requested:
            return WorkerReadiness(WorkerReadinessState.DRAINING)
        if self._delivery_is_closed():
            self._closed_reason = WorkerClosedReason.CONNECTION_CLOSED
            return WorkerReadiness(
                WorkerReadinessState.CLOSED,
                reason=WorkerClosedReason.CONNECTION_CLOSED,
            )
        if not self._has_subscribed_once or not self._engine_answered:
            return WorkerReadiness(WorkerReadinessState.STARTUP)
        if (
            self._delivery_lost
            or self._delivery_state() == "disconnected"
            or not self._subscription_active
        ):
            return WorkerReadiness(
                WorkerReadinessState.DEGRADED,
                transport=WorkerTransport.DELIVERY,
            )
        if self._request_available is False:
            return WorkerReadiness(
                WorkerReadinessState.DEGRADED,
                transport=WorkerTransport.REQUEST,
            )
        return WorkerReadiness(WorkerReadinessState.HEALTHY)

    def _observe_request(
        self, ok: bool, error: BaseException | None, operation: str = "unknown"
    ) -> None:
        if ok:
            self._record_request_success()
            return
        if error is not None:
            self._record_request_failure(error, operation=operation)

    def _record_request_success(self) -> None:
        now = self._clock()
        self._engine_answered = True
        self._request_available = True
        self._last_request_signal_at = now
        self._end_request_outage(now)

    def _record_request_failure(
        self, error: BaseException, operation: str = "unknown"
    ) -> None:
        if isinstance(error, (ServerError, MalformedReplyError)):
            self._engine_answered = True
            self._request_available = not is_infrastructure_error(error)
        elif is_infrastructure_error(error):
            self._request_available = False
        else:
            return
        now = self._clock()
        self._last_request_signal_at = now
        if self._request_available:
            self._end_request_outage(now)
        else:
            self._note_request_failure(operation, error, now)

    def _note_request_failure(
        self, operation: str, error: BaseException, now: float
    ) -> None:
        reason = _failure_reason(error)
        if self._request_outage is None:
            self._request_outage = _TransportOutage(
                now, _bounded_operation(operation), reason
            )
            if not self._stop_requested:
                logger.warning(
                    "worker: request transport unavailable operation=%s "
                    "reason=%s next=%s",
                    self._request_outage.operation,
                    reason,
                    _next_request_action(operation),
                )
        self._request_outage.record(operation, reason)

    def _end_request_outage(self, now: float) -> None:
        outage = self._request_outage
        if outage is None:
            return
        logger.info("worker: request transport restored %s", outage.summary(now))
        self._request_outage = None

    def _note_delivery_down(self, reason: str) -> None:
        if self._delivery_outage is not None:
            return
        self._delivery_outage = _TransportOutage(self._clock(), "subscribe", reason)
        logger.warning(
            "worker: delivery transport unavailable operation=subscribe "
            "reason=%s next=resubscribe with bounded backoff",
            reason,
        )

    def _note_delivery_up(self) -> None:
        outage = self._delivery_outage
        if outage is None:
            return
        outage.failures["subscribe"] = self._resubscribe_attempt
        logger.info(
            "worker: delivery transport restored %s", outage.summary(self._clock())
        )
        self._delivery_outage = None
        self._resubscribe_attempt = 0

    def _delivery_state(self) -> str | None:
        return getattr(self._network, "delivery_state", None)

    def _delivery_is_closed(self) -> bool:
        return self._delivery_closed or self._delivery_state() == "closed"

    def _register_connection_listener(self) -> None:
        if self._connection_listener_registered:
            return
        self._network.add_connection_listener(self._on_connection_state)
        self._connection_listener_registered = True

    def _unregister_connection_listener(self) -> None:
        if not self._connection_listener_registered:
            return
        self._connection_listener_registered = False
        remove = getattr(self._network, "_remove_connection_listener", None)
        if remove is not None:
            remove(self._on_connection_state)

    def _on_connection_state(self, state: str) -> None:
        if state == "closed":
            self._delivery_closed = True
            self._delivery_lost = True
            if self._stop_requested is False:
                subscriptions = tuple(self._subscriptions.values())
                if not subscriptions and self._subscription is not None:
                    subscriptions = (self._subscription,)
                for subscription in subscriptions:
                    task = asyncio.create_task(_safe_unsubscribe(subscription))
                    self._unsubscribe_tasks.add(task)
                    task.add_done_callback(self._unsubscribe_tasks.discard)
        elif state == "disconnected":
            self._delivery_lost = True
            if self._has_subscribed_once:
                self._note_delivery_down("disconnected")
        elif state == "connected":
            self._delivery_lost = False
            if self._subscription_active:
                self._note_delivery_up()

    def _mark_closed(self, reason: WorkerClosedReason) -> None:
        if self._closed_reason is not None or self._stop_requested:
            return
        self._closed_reason = reason

    async def _maybe_probe_request_transport(self) -> None:
        if not self._subscription_active or self._delivery_is_closed():
            return
        now = self._clock()
        signals = [
            value
            for value in (self._last_request_signal_at, self._last_probe_at)
            if value is not None
        ]
        if signals and now - max(signals) < _READINESS_PROBE_INTERVAL_SECS:
            return
        if self._next_probe_at is not None and now < self._next_probe_at:
            return
        if self._probe_lock is None:
            self._probe_lock = asyncio.Lock()
        async with self._probe_lock:
            now = self._clock()
            signals = [
                value
                for value in (self._last_request_signal_at, self._last_probe_at)
                if value is not None
            ]
            if signals and now - max(signals) < _READINESS_PROBE_INTERVAL_SECS:
                return
            if self._next_probe_at is not None and now < self._next_probe_at:
                return
            self._last_probe_at = now
            error: BaseException | None = None
            try:
                async with asyncio.timeout(_READINESS_PROBE_TIMEOUT_SECS):
                    await discover_engine(self._network.unobserved)
                self._engine_answered = True
                self._request_available = True
            except EngineIncompatibleError:
                self._engine_answered = True
                self._request_available = True
            except EngineUnavailableError as exc:
                if isinstance(exc.__cause__, ServerError):
                    self._engine_answered = True
                self._request_available = False
                if isinstance(exc.__cause__, BaseException):
                    error = exc.__cause__
                else:
                    error = exc
            except ServerError as exc:
                self._engine_answered = True
                self._request_available = not is_infrastructure_error(exc)
                error = exc
            except TimeoutError as exc:
                self._request_available = False
                error = exc
            except Exception as exc:
                if is_infrastructure_error(exc):
                    self._request_available = False
                    error = exc
                else:
                    self._engine_answered = True
                    self._request_available = True
                    error = exc
            now = self._clock()
            self._last_request_signal_at = now
            if self._request_available:
                self._record_request_success()
            else:
                self._record_request_failure(
                    error
                    if error is not None
                    else EngineUnavailableError("probe failed"),
                    operation="engine.info",
                )
            self._next_probe_at = now + _probe_delay(_READINESS_PROBE_INTERVAL_SECS)

    def retry_attempt(self, task_id: str) -> int:
        """Return application failures charged to `task_id`.

        With run-wide accounting this mirrors the engine-retained count and
        continues across worker replacement. In the fallback it is the
        worker-local counter and a replacement worker starts at 0. It
        excludes transport failures, lease loss, suspension and replay
        divergence. Eviction from the bounded local cache can reset the
        fallback count.
        """
        return self._failed_attempts.count(task_id)

    def retry_attempt_scope(self, task_id: str) -> RetryAttemptScope:
        """Return where the task's application retry count is accounted."""
        return self._retry_scopes.get(task_id, "worker-local")

    def _remember_retry_scope(self, task_id: str, scope: RetryAttemptScope) -> None:
        self._retry_scopes.pop(task_id, None)
        self._retry_scopes[task_id] = scope
        if len(self._retry_scopes) > _RETRY_SCOPE_CAPACITY:
            oldest = next(iter(self._retry_scopes))
            self._retry_scopes.pop(oldest, None)

    async def _retry_accounting_enabled(self) -> bool:
        """Whether the responding engine retains run-wide retry accounting."""
        if self._retry_accounting_available is not None:
            return self._retry_accounting_available
        if self._retry_accounting_discovery is None:
            self._retry_accounting_discovery = asyncio.create_task(
                self._discover_retry_accounting()
            )
        try:
            return await self._retry_accounting_discovery
        finally:
            self._retry_accounting_discovery = None

    async def _discover_retry_accounting(self) -> bool:
        info = self._engine_info
        if info is None:
            try:
                discovery_network = getattr(self._network, "unobserved", self._network)
                info = await discover_engine(discovery_network)
            except Exception:
                self._retry_accounting_available = False
                return False
            self._engine_info = info
        available = RETRY_ACCOUNTING_CAPABILITY in info.capabilities
        self._retry_accounting_available = available
        return available

    async def _task_retry_state(
        self, task_id: str, task: dict[str, Any]
    ) -> tuple[int, RetryAttemptScope]:
        """Read the retry count and scope for one acquired task."""
        envelope_present = (
            task.get("attemptCount") is not None or task.get("policyId") is not None
        )
        if envelope_present:
            self._retry_accounting_available = True
            durable = True
        else:
            durable = await self._retry_accounting_enabled()
        if durable:
            retained = task.get("attemptCount")
            count = (
                retained
                if isinstance(retained, int)
                and not isinstance(retained, bool)
                and retained >= 0
                else 0
            )
            self._failed_attempts.set_count(task_id, count)
            scope: RetryAttemptScope = "run-wide"
        else:
            count = self._failed_attempts.count(task_id)
            scope = "worker-local"
        self._remember_retry_scope(task_id, scope)
        return count, scope

    def register(
        self,
        name: str,
        fn: Callable[..., Any],
        retry: RetryPolicy | None = None,
        version: str | int | None = None,
        idempotent: bool = True,
    ) -> None:
        """Register a function under `name` at an optional deployment version.

        `fn` must accept `(ctx: Context, *args, **kwargs)` and may be
        a generator function, `async`, or synchronous.

        `retry` defaults to `NeverRetry` (no retries). When the engine
        advertises run-wide retry accounting the budget is retained across
        worker replacement; otherwise it is worker-local.

        Omitting `version` registers the legacy function name. A version is an
        opaque token matching ``[A-Za-z0-9_-]{1,64}``. Integer versions are
        accepted for compatibility and converted to their decimal token.
        Registration after :meth:`start` is rejected.

        `idempotent` defaults to True: an interrupted attempt is simply run
        again. Pass False when running the function twice is unsafe; an
        attempt that started and left no recorded outcome is then reported
        to the caller as :class:`EffectInterruptedError` instead of rerun.
        """
        if self._registration_closed:
            raise RuntimeError("functions must be registered before worker start")
        if name.startswith(RESERVED_PREFIX):
            raise ValueError(
                f"function name must not start with {RESERVED_PREFIX!r}: {name!r}"
            )
        version_key = normalize_function_version(version)
        ref = (name, version_key)
        if idempotent:
            self._non_idempotent.discard(ref)
        else:
            self._non_idempotent.add(ref)
        policy = retry if retry is not None else DEFAULT_RETRY
        retry_policy_id(policy)
        self._registry.setdefault(name, {})[version_key] = fn
        self._retry_policies[ref] = policy

    @property
    def declaration(self) -> tuple[WorkerFunction, ...]:
        """The full function/version declaration sent to the engine."""
        pairs = [
            WorkerFunction(function=name, version=version)
            for name, versions in self._registry.items()
            for version in versions
        ]
        if len(pairs) > MAX_WORKER_DECLARATION_PAIRS:
            raise ValueError(
                "worker declaration exceeds "
                f"{MAX_WORKER_DECLARATION_PAIRS} function/version pairs"
            )
        return tuple(pairs)

    @property
    def subscriptions(self) -> tuple[WorkerSubscription, ...]:
        """Active execute subscriptions and their queue groups."""
        specs = {
            (spec.subject, spec.queue_group): spec
            for spec in self._subscription_specs()
        }
        return tuple(specs[key] for key in self._subscriptions if key in specs)

    def _has_legacy_registration(self) -> bool:
        return any(None in versions for versions in self._registry.values())

    def _has_versioned_registration(self) -> bool:
        return any(
            version is not None
            for versions in self._registry.values()
            for version in versions
        )

    def _subscription_specs(self) -> list[WorkerSubscription]:
        specs: list[WorkerSubscription] = []
        if self._has_legacy_registration():
            specs.append(
                WorkerSubscription(worker_subject(self._group), "workflow-consumers")
            )
        for name, versions in self._registry.items():
            for version in versions:
                if version is None:
                    continue
                specs.append(
                    WorkerSubscription(
                        versioned_worker_subject(self._group, version),
                        versioned_queue_group(name, version),
                    )
                )
        return specs

    def _declaration_wire(self) -> list[dict[str, str]]:
        declaration = self.declaration
        # A worker with no versioned registration keeps the legacy wire shape.
        if not self._has_versioned_registration():
            return []
        return [pair.model_dump_wire() for pair in declaration]

    def _lookup_legacy(
        self, func_ref: str
    ) -> tuple[Callable[..., Any] | None, tuple[str, str | None]]:
        """Resolve an untagged run, including the previous release's format."""
        name, version = _parse_func_ref(func_ref)
        versions = self._registry.get(name)
        if versions is None:
            return None, (name, version)
        if version is not None:
            fn = versions.get(version)
            if fn is not None:
                return fn, (name, version)
            fn = versions.get(None)
            if fn is not None:
                return fn, (name, None)
            return None, (name, version)
        fn = versions.get(None)
        if fn is not None:
            return fn, (name, None)
        # The previous release dispatched a plain reference to version 1.
        fn = versions.get("1")
        if fn is not None:
            return fn, (name, "1")
        return None, (name, None)

    def _lookup_versioned(self, name: str, version: str) -> Callable[..., Any] | None:
        versions = self._registry.get(name)
        if versions is None:
            return None
        return versions.get(version)

    def _lookup_fn(self, func_ref: str) -> Callable[..., Any] | None:
        """Look up a function by its wire reference (``name`` or ``name@version``)."""
        return self._lookup_legacy(func_ref)[0]

    def _flat_registry(self) -> dict[str, Callable[..., Any]]:
        """Return a flat name->callable dict for the coroutine engine.

        The engine uses names as-is. Legacy registrations are exposed under
        the plain name and versioned registrations under ``name@version``.
        """
        flat: dict[str, Callable[..., Any]] = {}
        for name, versions in self._registry.items():
            for version, fn in versions.items():
                if version is None:
                    flat[name] = fn
                else:
                    flat[f"{name}@{version}"] = fn
        return flat

    def _non_idempotent_refs(self) -> frozenset[str]:
        """Wire references (``name`` and ``name@version``) of non-idempotent functions."""
        refs: set[str] = set()
        for name, version in self._non_idempotent:
            if version is None:
                refs.add(name)
            else:
                refs.add(f"{name}@{version}")
        return frozenset(refs)

    def with_dependency(self, key: str, value: Any) -> None:
        """Register a dependency available via `ctx.get_dependency(key)`."""
        self._dependencies[key] = value

    async def start(self) -> None:
        """Subscribe and process execute messages until cancelled.

        Configured capability requirements are checked before the worker
        subscribes, so an incompatible engine cannot deliver work or invoke
        user code. The check observes only the engine instance that answers.

        Raises `ConnectionError` immediately if NATS is unreachable so callers
        learn about a bad nats_url at startup rather than silently polling.
        After the first subscription, a lost delivery transport is retried
        until the connection closes for good.
        """
        if self._network_closed and self._owns_connection:
            raise RuntimeError(
                "worker cannot be restarted after its SDK-owned connection "
                "was closed; create a new client and worker"
            )
        self._generation += 1
        generation = self._generation
        self._stop_event = asyncio.Event()
        self._stop_requested = False
        self._closed_reason = None
        self._subscription_active = False
        self._has_subscribed_once = False
        self._delivery_lost = False
        self._delivery_closed = False
        self._engine_answered = False
        self._request_available = None
        self._last_request_signal_at = None
        self._last_probe_at = None
        self._request_outage = None
        self._delivery_outage = None
        self._resubscribe_attempt = 0
        self._next_probe_at = None
        self._announced = False
        self._subscriptions = {}
        self._start_event_dispatcher()
        self._register_connection_listener()
        try:
            try:
                await self._check_engine_capabilities()
            except EngineIncompatibleError:
                self._mark_closed(WorkerClosedReason.ENGINE_INCOMPATIBLE)
                raise
            except Exception:
                self._mark_closed(WorkerClosedReason.START_FAILED)
                raise
            if self._generation != generation or self._stop_event.is_set():
                return
            # Fail before subscribing when the declaration cannot be sent.
            self._declaration_wire()
            while True:
                if self._generation != generation or self._stop_event.is_set():
                    return
                specs = self._subscription_specs()
                if not specs:
                    self._registration_closed = True
                    self._has_subscribed_once = True
                    self._subscription_active = True
                    self._running = True
                    await self._stop_event.wait()
                    return
                subscriptions: dict[tuple[str, str], Any] = {}
                try:
                    for spec in specs:
                        logger.debug(
                            "worker subscribing to subject=%s queue=%s pid=%s",
                            spec.subject,
                            spec.queue_group,
                            self._pid,
                        )
                        subscriptions[
                            (spec.subject, spec.queue_group)
                        ] = await self._network.subscribe(
                            spec.subject, queue_group=spec.queue_group
                        )
                except Exception as exc:
                    for subscription in subscriptions.values():
                        await _safe_unsubscribe(subscription)
                    if not self._has_subscribed_once:
                        self._mark_closed(WorkerClosedReason.START_FAILED)
                        if isinstance(exc, ConnectionError):
                            raise
                        raise ConnectionError(
                            f"worker failed to connect to NATS: {exc}"
                        ) from exc
                    self._resubscribe_attempt += 1
                    self._note_delivery_down(_failure_reason(exc))
                    self._delivery_lost = True
                    if self._delivery_is_closed():
                        self._mark_closed(WorkerClosedReason.CONNECTION_CLOSED)
                        return
                    if not await self._wait_before_resubscribe(generation):
                        return
                    continue

                if self._generation != generation or self._stop_event.is_set():
                    for subscription in subscriptions.values():
                        await _safe_unsubscribe(subscription)
                    return
                self._subscriptions = subscriptions
                legacy_subject = worker_subject(self._group)
                self._subscription = next(
                    (
                        subscription
                        for (subject, _), subscription in subscriptions.items()
                        if subject == legacy_subject
                    ),
                    next(iter(subscriptions.values())),
                )
                self._subscription_active = True
                self._has_subscribed_once = True
                self._registration_closed = True
                self._delivery_lost = False
                self._note_delivery_up()
                self._resubscribe_attempt = 0
                if self._delivery_is_closed():
                    for subscription in subscriptions.values():
                        await _safe_unsubscribe(subscription)
                    self._mark_closed(WorkerClosedReason.CONNECTION_CLOSED)
                    return
                self._running = True
                await self._announce_once()
                if len(subscriptions) == 1:
                    subscription = next(iter(subscriptions.values()))
                    try:
                        async for msg in subscription.messages:
                            task = asyncio.create_task(
                                self._run_admitted(msg.data, generation)
                            )
                            self._active_tasks.add(task)
                            task.add_done_callback(self._on_active_task_done)
                    except asyncio.CancelledError:
                        raise
                    except Exception:
                        logger.debug("worker: subscription ended", exc_info=True)
                    finally:
                        await _safe_unsubscribe(subscription)
                        self._subscription_active = False
                        self._subscriptions = {}
                        self._subscription = None
                else:
                    consumers = [
                        asyncio.create_task(
                            self._consume_subscription(subscription, generation)
                        )
                        for subscription in subscriptions.values()
                    ]
                    try:
                        await asyncio.wait(
                            consumers, return_when=asyncio.FIRST_COMPLETED
                        )
                    except asyncio.CancelledError:
                        raise
                    finally:
                        for consumer in consumers:
                            consumer.cancel()
                        await asyncio.gather(*consumers, return_exceptions=True)
                        for subscription in subscriptions.values():
                            await _safe_unsubscribe(subscription)
                        self._subscription_active = False
                        self._subscriptions = {}
                        self._subscription = None

                if self._generation != generation or self._stop_event.is_set():
                    return
                for subscription in subscriptions.values():
                    await _safe_unsubscribe(subscription)
                if self._delivery_is_closed():
                    self._mark_closed(WorkerClosedReason.CONNECTION_CLOSED)
                    return
                self._delivery_lost = True
                self._note_delivery_down("subscription_ended")
                if not await self._wait_before_resubscribe(generation):
                    return
        except asyncio.CancelledError:
            pass
        finally:
            if self._generation == generation:
                self._begin_stop()
            for subscription in self._subscriptions.values():
                await _safe_unsubscribe(subscription)
            self._subscriptions = {}
            await self._join_active()
            self._unregister_connection_listener()
            if self._generation == generation:
                self._subscription = None
                self._subscription_active = False
                if not self._stop_requested and self._closed_reason is None:
                    self._closed_reason = WorkerClosedReason.STOPPED
                self._close_event_dispatcher()

    async def _consume_subscription(self, subscription: Any, generation: int) -> None:
        try:
            async for msg in subscription.messages:
                task = asyncio.create_task(self._run_admitted(msg.data, generation))
                self._active_tasks.add(task)
                task.add_done_callback(self._on_active_task_done)
        except asyncio.CancelledError:
            raise
        except Exception:
            logger.debug("worker: subscription ended", exc_info=True)
            raise

    async def _announce_once(self) -> None:
        if self._announced:
            return
        self._announced = True
        declaration = self._declaration_wire()
        if not declaration:
            return
        env = _make_envelope(
            "worker.announce",
            {"group": self._group, "declaration": declaration},
        )
        try:
            announce_network = getattr(self._network, "unobserved", self._network)
            await announce_network.send(env)
            logger.debug("worker: announced group=%s", self._group)
        except Exception as exc:
            _log_request_failure(
                logging.WARNING,
                "worker: announce failed group=%s: %s",
                self._group,
                exc,
                error=exc,
            )

    def _note_version_mismatch(self, delivery: TaskDelivery) -> None:
        if delivery in self._version_mismatch_logged:
            return
        self._version_mismatch_logged[delivery] = None
        if len(self._version_mismatch_logged) > _VERSION_MISMATCH_LOG_CAPACITY:
            oldest = next(iter(self._version_mismatch_logged))
            self._version_mismatch_logged.pop(oldest, None)
        logger.debug(
            "worker: task is not for this worker's declaration task_id=%s version=%d",
            delivery.task_id,
            delivery.version,
        )

    async def _wait_before_resubscribe(self, generation: int) -> bool:
        while self._generation == generation and not self._stop_event.is_set():
            if self._delivery_is_closed():
                self._mark_closed(WorkerClosedReason.CONNECTION_CLOSED)
                return False
            state = self._delivery_state()
            await asyncio.sleep(self._resubscribe_delay())
            if self._generation != generation or self._stop_event.is_set():
                return False
            if self._delivery_is_closed():
                self._mark_closed(WorkerClosedReason.CONNECTION_CLOSED)
                return False
            if state in (None, "connected"):
                return True
        return False

    def _resubscribe_delay(self) -> float:
        attempt = max(self._resubscribe_attempt, 1)
        ceiling = min(
            _RESUBSCRIBE_MAX_DELAY_SECS,
            _RESUBSCRIBE_DELAY_SECS * (2 ** min(attempt, 16)),
        )
        return random.uniform(ceiling / 2, ceiling)

    def _effective_required_capabilities(self) -> frozenset[str]:
        required = set(self._required_capabilities)
        if self._has_versioned_registration():
            required.update(
                {
                    TASK_VERSION_ADMISSION_CAPABILITY,
                    TASK_VERSION_ROUTING_CAPABILITY,
                }
            )
        return frozenset(required)

    async def _check_engine_capabilities(self) -> None:
        self._engine_info = None
        required = self._effective_required_capabilities()
        if not required and not self._optional_capabilities:
            return

        try:
            info = await discover_engine(self._network)
        except EngineIncompatibleError:
            self._engine_answered = True
            self._request_available = True
            if required:
                raise
            logger.warning(
                "worker: optional engine discovery unavailable",
                exc_info=True,
            )
            return
        except EngineUnavailableError as exc:
            if isinstance(exc.__cause__, ServerError):
                self._engine_answered = True
            self._request_available = False
            if required:
                raise
            logger.warning(
                "worker: optional engine discovery unavailable",
                exc_info=True,
            )
            return
        except EngineDiscoveryError:
            if required:
                raise
            logger.warning(
                "worker: optional engine discovery unavailable",
                exc_info=True,
            )
            return

        self._engine_answered = True
        self._request_available = True
        self._engine_info = info
        missing_required = required.difference(info.capabilities)
        if missing_required:
            raise EngineIncompatibleError(
                "engine is missing required capabilities: "
                + ", ".join(sorted(missing_required)),
                missing_capabilities=frozenset(missing_required),
                engine_info=info,
            )

        missing_optional = self._optional_capabilities.difference(info.capabilities)
        if missing_optional:
            logger.warning(
                "worker: optional engine capabilities unavailable: %s",
                ", ".join(sorted(missing_optional)),
            )

    async def stop(self, timeout: float | None = None) -> WorkerStopResult:
        """Stop intake, drain admitted deliveries, then release the connection.

        Deliveries waiting for a concurrency permit are cancelled before they
        can acquire a lease. Deliveries that already hold a permit are drained.
        ``timeout`` is in seconds. A handler that never settles keeps the
        default stop operation pending. When the deadline expires, the worker
        returns an unknown-outcome result while active tasks remain owned by
        the caller's process.

        An application-owned network is left open. A connection opened by
        ``Client.connect`` is closed once the last worker using it stops.
        """
        if timeout is not None and (not math.isfinite(timeout) or timeout < 0):
            raise ValueError("stop timeout must be a finite non-negative number")
        self._stop_requested = True
        self._stop_in_progress = True
        try:
            self._begin_stop()
            subscriptions = tuple(self._subscriptions.values())
            self._subscriptions = {}
            self._subscription = None
            for subscription in subscriptions:
                await _safe_unsubscribe(subscription)

            if timeout is None:
                await self._join_active()
                await self._finish_stop()
                return WorkerStopResult("drained")

            drain = asyncio.create_task(self._join_active())
            done, _ = await asyncio.wait({drain}, timeout=timeout)
            if drain in done:
                await drain
                await self._finish_stop()
                return WorkerStopResult("drained")
            if self._running_handlers == 0:
                await drain
                await self._finish_stop()
                return WorkerStopResult("drained")
            self._start_drain_finalizer()
            return WorkerStopResult(
                "deadline",
                unknown_outcome=True,
                active_deliveries=self._running_handlers,
            )
        finally:
            self._stop_in_progress = False

    async def _finish_stop(self) -> None:
        if self._closed_reason is None:
            self._closed_reason = WorkerClosedReason.STOPPED
        self._subscription_active = False
        await self._close_owned_connection()
        self._close_event_dispatcher()
        self._unregister_connection_listener()

    def _start_drain_finalizer(self) -> None:
        if self._drain_finalizer is not None and not self._drain_finalizer.done():
            return

        async def finalize() -> None:
            await self._join_active()
            if self._closed_reason is None:
                self._closed_reason = WorkerClosedReason.STOPPED
            await self._close_owned_connection()
            self._close_event_dispatcher()

        self._drain_finalizer = asyncio.create_task(finalize())

    def _on_active_task_done(self, task: asyncio.Task[None]) -> None:
        self._active_tasks.discard(task)
        if (
            self._stop_requested
            and not self._stop_in_progress
            and not self._active_tasks
        ):
            self._start_drain_finalizer()

    async def _close_owned_connection(self) -> None:
        if self._network_closed:
            return
        self._network_closed = True
        try:
            if self._connection_owner is not None:
                await self._connection_owner.release_worker()
            elif self._owns_connection:
                await self._network.close()
        except Exception:
            logger.debug("worker: failed to close owned connection", exc_info=True)

    def _begin_stop(self) -> None:
        self._running = False
        self._stop_event.set()
        current = asyncio.current_task()
        for task in tuple(self._queued_tasks):
            if task is not current:
                task.cancel()

    async def _join_active(self) -> None:
        unsubscribe_tasks = getattr(self, "_unsubscribe_tasks", ())
        while self._active_tasks or unsubscribe_tasks:
            pending = tuple(self._active_tasks) + tuple(unsubscribe_tasks)
            if not pending:
                break
            await asyncio.gather(*pending, return_exceptions=True)
            # A gather of already-finished tasks can complete without
            # yielding, so let their done callbacks drain the set.
            await asyncio.sleep(0)
            unsubscribe_tasks = getattr(self, "_unsubscribe_tasks", ())

    async def _run_admitted(self, raw: bytes, generation: int | None = None) -> None:
        generation = self._generation if generation is None else generation
        if not self._running or generation != self._generation:
            return
        stop_event = self._stop_event
        if self._admission is None:
            await self._run_admitted_handler(raw, stop_event)
            return

        current = asyncio.current_task()
        assert current is not None
        self._queued_tasks.add(current)
        try:
            async with self._admission:
                self._queued_tasks.discard(current)
                if not self._running or generation != self._generation:
                    return
                await self._run_admitted_handler(raw, stop_event)
        finally:
            self._queued_tasks.discard(current)

    async def _run_admitted_handler(
        self, raw: bytes, stop_event: asyncio.Event
    ) -> None:
        if not self._running:
            return
        self._running_handlers += 1
        try:
            await self._handle_message(raw, stop_event=stop_event)
        finally:
            self._running_handlers -= 1

    async def _handle_message(
        self, raw: bytes, *, stop_event: asyncio.Event | None = None
    ) -> None:
        try:
            payload = json.loads(raw)
        except (json.JSONDecodeError, ValueError):
            logger.warning("worker: invalid JSON in message, ignoring")
            return

        if payload.get("kind") != "execute":
            logger.debug("worker: ignoring message kind=%s", payload.get("kind"))
            return

        execute_msg = ExecuteMsg.model_validate(payload)
        task_id = execute_msg.task_id
        task_version = execute_msg.task_version

        parked_reason = self._parked_tasks.get(task_id)
        if parked_reason is not None:
            logger.error(
                "worker: task parked task_id=%s reason=%s",
                task_id,
                parked_reason,
            )
            return

        delivery = TaskDelivery(task_id, task_version)
        if delivery in self._held_deliveries:
            logger.debug(
                "worker: duplicate delivery dropped task_id=%s version=%d",
                task_id,
                task_version,
            )
            return
        self._held_deliveries.add(delivery)

        logger.info(
            "worker: received execute task_id=%s version=%d", task_id, task_version
        )

        try:
            await self._execute_task(task_id, task_version, stop_event=stop_event)
        except Exception as exc:
            if _is_transport_failure(exc):
                logger.debug(
                    "worker: transport failure executing task_id=%s",
                    task_id,
                    exc_info=True,
                )
            else:
                logger.exception(
                    "worker: unhandled error executing task_id=%s", task_id
                )
        finally:
            self._held_deliveries.discard(delivery)

    def _park_task(self, task_id: str, error: ProtectionError) -> None:
        self._parked_tasks.pop(task_id, None)
        self._parked_tasks[task_id] = error.reason
        if len(self._parked_tasks) > _RETRY_SCOPE_CAPACITY:
            oldest = next(iter(self._parked_tasks))
            self._parked_tasks.pop(oldest, None)

    async def _park_after_protection_error(
        self, task_id: str, error: ProtectionError, marker_id: str | None
    ) -> None:
        self._park_task(task_id, error)

    async def _observe_heartbeat_notices(
        self,
        notices: Any,
        task_id: str,
        version: int,
        cancellation: CancellationState,
    ) -> None:
        if not isinstance(notices, list):
            return
        for raw in notices:
            await asyncio.sleep(0)
            try:
                notice = CancellationNotice.model_validate(raw)
            except Exception:
                continue
            if notice.id != task_id or notice.lease is None:
                continue
            if notice.lease.pid != self._pid or notice.lease.version != version:
                continue
            cancellation.observe(notice)

    def _schedule_cancellation_cleanup(
        self,
        task_id: str,
        version: int,
        cancellation: CancellationState,
    ) -> None:
        cancellation.cleanup_task = asyncio.create_task(
            self._cleanup_and_ack(task_id, version, cancellation)
        )

    @staticmethod
    def _unknown_cleanup_effect(evidence: str) -> CancelEffect:
        return CancelEffect(certainty="unknown", evidence=evidence)

    async def _invoke_cleanup_hook(self, hook: Any) -> Any:
        if inspect.iscoroutinefunction(hook):
            return await hook()
        result = await asyncio.to_thread(hook)
        if inspect.isawaitable(result):
            return await result
        return result

    async def _await_cleanup_hook(self, hook: Any) -> Any:
        task = asyncio.create_task(self._invoke_cleanup_hook(hook))
        try:
            done, _ = await asyncio.wait({task}, timeout=self._cleanup_timeout)
        except BaseException:
            task.cancel()
            raise
        if task in done:
            return await task
        task.cancel()
        task.add_done_callback(_consume_task_result)
        raise _CleanupHookTimedOut

    def _cleanup_effect(self, result: Any) -> CancelEffect:
        effect = (
            result
            if isinstance(result, CancelEffect)
            else CancelEffect.model_validate(result)
        )
        if effect.evidence is not None:
            if "\x00" in effect.evidence:
                raise ValueError("cleanup effect evidence contains null bytes")
            if len(effect.evidence.encode("utf-8")) > 2048:
                raise ValueError("cleanup effect evidence exceeds 2048 bytes")
        return effect

    async def _run_cleanup_hook(
        self, cancellation: CancellationState
    ) -> tuple[str, CancelEffect]:
        hook = cancellation.cleanup_hook
        if hook is None:
            return "skipped", self._unknown_cleanup_effect(
                "no cleanup hook was registered; worker could not determine "
                "the external effect"
            )
        try:
            result = await self._await_cleanup_hook(hook)
        except _CleanupHookTimedOut:
            return "timed_out", self._unknown_cleanup_effect(
                "cleanup hook exceeded its bound; worker could not determine "
                "the external effect"
            )
        except asyncio.CancelledError:
            current = asyncio.current_task()
            if current is not None and current.cancelling():
                raise
            logger.debug("cleanup hook canceled itself", exc_info=True)
            return "failed", self._unknown_cleanup_effect(
                "cleanup hook failed; worker could not determine the external effect"
            )
        except Exception:
            logger.debug("cleanup hook raised", exc_info=True)
            return "failed", self._unknown_cleanup_effect(
                "cleanup hook failed; worker could not determine the external effect"
            )
        if isinstance(result, BaseException):
            return "failed", self._unknown_cleanup_effect(
                "cleanup hook returned an error; worker could not determine "
                "the external effect"
            )
        if result is None:
            return "completed", self._unknown_cleanup_effect(
                "cleanup hook returned no effect evidence; worker could not "
                "determine the external effect"
            )
        try:
            effect = self._cleanup_effect(result)
        except Exception:
            return "failed", self._unknown_cleanup_effect(
                "cleanup hook returned invalid effect evidence; worker could "
                "not determine the external effect"
            )
        return "completed", effect

    async def _cleanup_and_ack(
        self,
        task_id: str,
        version: int,
        cancellation: CancellationState,
    ) -> None:
        if not cancellation.begin_cleanup():
            return
        outcome, effect = await self._run_cleanup_hook(cancellation)
        if not cancellation.begin_ack():
            return
        try:
            await Cancellations(self._network)._ack(
                task_id,
                self._pid,
                version,
                effect,
                CancelCleanup(outcome=outcome),
            )
        except Exception as exc:
            _log_request_failure(
                logging.WARNING,
                "worker: cancellation acknowledgement failed task_id=%s: %s",
                task_id,
                exc,
                error=exc,
            )

    async def _discover_late_cancellation(
        self,
        task_id: str,
        version: int,
        cancellation: CancellationState,
    ) -> bool:
        if cancellation.canceled:
            return True
        if not cancellation.begin_late_discovery():
            return False
        try:
            result = await Cancellations(self._network).get(task_id)
        except ServerError as exc:
            if exc.status == 404:
                return False
            _log_request_failure(
                logging.WARNING,
                "worker: late cancellation read failed task_id=%s: %s",
                task_id,
                exc,
                error=exc,
            )
            return False
        except Exception as exc:
            _log_request_failure(
                logging.WARNING,
                "worker: late cancellation read failed task_id=%s: %s",
                task_id,
                exc,
                error=exc,
            )
            return False
        record = result.cancellation
        if record.winner != "canceled" or record.lease is None:
            return False
        if record.lease.pid != self._pid or record.lease.version != version:
            return False
        cancellation.observe(record)
        return True

    async def _execute_task(
        self,
        task_id: str,
        task_version: int,
        *,
        stop_event: asyncio.Event | None = None,
    ) -> None:
        parked_reason = self._parked_tasks.get(task_id)
        if parked_reason is not None:
            logger.error(
                "worker: task parked task_id=%s reason=%s",
                task_id,
                parked_reason,
            )
            return
        # 1. Acquire the task
        declaration = self._declaration_wire()
        acquire = TaskAcquireData(
            id=task_id,
            version=task_version,
            pid=self._pid,
            ttl=_TASK_TTL_MS,
            declaration=declaration,
        )
        acquire_env = _make_envelope(
            "task.acquire",
            acquire.model_dump_wire(),
        )
        try:
            acquire_resp = await self._network.send(acquire_env)
        except ServerError as e:
            if is_version_mismatch(e):
                self._note_version_mismatch(TaskDelivery(task_id, task_version))
                return
            if isinstance(e, UnknownReplyError):
                logger.error(
                    "worker: unrecognized reply, stopping acquire task_id=%s: %s",
                    task_id,
                    e,
                )
                return
            if e.status == 409:
                logger.info("worker: task already acquired, task_id=%s", task_id)
            else:
                logger.error(
                    "worker: acquire failed task_id=%s status=%d", task_id, e.status
                )
            if e.status in (404, 409):
                self._failed_attempts.forget(task_id)
            return
        except Exception as exc:
            if is_infrastructure_error(exc):
                logger.debug("worker: acquire failed task_id=%s: %s", task_id, exc)
                return
            raise

        task_resp = acquire_resp.data.get("task", {})
        acquired_version = task_resp.get("version", task_version)
        state = self._event_state
        run = (
            self._begin_handler(state, task_id, task_version)
            if state is not None
            else None
        )
        cancellation = CancellationState(task_id)
        cancellation.on_observe = lambda: self._schedule_cancellation_cleanup(
            task_id, acquired_version, cancellation
        )

        # 2. Start heartbeat loop
        ownership_lost = asyncio.Event()
        heartbeat_task = asyncio.create_task(
            _heartbeat_loop(
                self._network,
                self._pid,
                task_id,
                acquired_version,
                _TASK_TTL_MS,
                stopping=stop_event,
                ownership_lost=ownership_lost,
                run=run,
                on_cancellations=lambda notices: self._observe_heartbeat_notices(
                    notices, task_id, acquired_version, cancellation
                ),
            )
        )

        try:
            # 3. Fetch the promise to get the param
            promise_env = _make_envelope("promise.get", {"id": task_id})
            try:
                promise_resp = await self._network.send(promise_env)
            except Exception as e:
                if is_infrastructure_error(e):
                    logger.debug(
                        "worker: promise.get failed, releasing task task_id=%s: %s",
                        task_id,
                        e,
                    )
                    await self._release_task(
                        task_id,
                        acquired_version,
                        ownership_lost=ownership_lost,
                        run=run,
                    )
                    return
                if not isinstance(e, ServerError):
                    raise
                logger.error(
                    "worker: promise.get failed task_id=%s status=%d", task_id, e.status
                )
                return

            promise_data = promise_resp.data.get("promise", promise_resp.data)
            promise_tags = promise_data.get("tags", {}) or {}
            param_raw = promise_data.get("param", {})

            # 4. Decode the param
            try:
                self._codec.validate_tags(promise_tags)
                if getattr(self._codec, "protected", False):
                    decoded_param = self._codec.decode(
                        param_raw,
                        promise_id=task_id,
                        field="param",
                    )
                else:
                    param_value = Value.model_validate(param_raw)
                    decoded_param = decode_with_context(
                        self._codec,
                        param_value,
                        promise_id=task_id,
                        field="param",
                    )
            except ProtectionError as exc:
                self._park_task(task_id, exc)
                logger.error(
                    "worker: protected param unreadable, parking "
                    "task_id=%s error=%s reason=%s",
                    task_id,
                    type(exc).__name__,
                    exc.reason,
                )
                return
            except Exception:
                logger.exception(
                    "worker: failed to decode param for task_id=%s", task_id
                )
                await self._fulfill_reject(
                    task_id,
                    acquired_version,
                    "failed to decode param",
                    ownership_lost=ownership_lost,
                    run=run,
                )
                return

            if not isinstance(decoded_param, dict):
                func_name = task_id
                func_args: tuple[Any, ...] = ()
                func_kwargs: dict[str, Any] = {}
            else:
                func_name = decoded_param.get("func", task_id)
                func_args = tuple(decoded_param.get("args", ()))
                func_kwargs = decoded_param.get("kwargs", {})

            required_version = promise_tags.get(FUNCTION_VERSION_TAG)
            if required_version is not None:
                func_name = promise_tags.get(FN_TAG) or _parse_func_ref(func_name)[0]
                fn = self._lookup_versioned(func_name, required_version)
                ref = (func_name, required_version)
            else:
                fn, ref = self._lookup_legacy(func_name)
            if fn is None:
                logger.error("worker: no function registered for name=%s", func_name)
                await self._fulfill_reject(
                    task_id,
                    acquired_version,
                    f"function not found: {func_name}",
                    ownership_lost=ownership_lost,
                    run=run,
                )
                return

            # 5. Execute the function with retry
            retry_policy = self._retry_policies.get(ref, DEFAULT_RETRY)
            retry_attempt, retry_scope = await self._task_retry_state(
                task_id, task_resp
            )
            if retry_scope == "run-wide":
                retained_policy = task_resp.get("policyId")
                if retained_policy is not None:
                    policy_id = retry_policy_id(retry_policy)
                    if retained_policy != policy_id:
                        error = RetryPolicyMismatchError(
                            task_id,
                            acquired_version,
                            retained_policy,
                            policy_id,
                        )
                        try:
                            await self._reject_retry_policy_mismatch(
                                task_id,
                                acquired_version,
                                error,
                                ownership_lost=ownership_lost,
                                run=run,
                            )
                        except ProtectionError as protection_error:
                            self._park_task(task_id, protection_error)
                            logger.error(
                                "worker: protected failure write refused, parking "
                                "task_id=%s error=%s reason=%s",
                                task_id,
                                type(protection_error).__name__,
                                protection_error.reason,
                            )
                        return
            next_marker: int | None = None
            if ref in self._non_idempotent:
                try:
                    next_marker, pending_marker = await self._probe_inflight(task_id)
                except StoreUnavailableError as exc:
                    _log_request_failure(
                        logging.WARNING,
                        "worker: store unavailable, releasing task task_id=%s: %s",
                        task_id,
                        exc,
                        error=exc,
                    )
                    await self._release_task(
                        task_id,
                        acquired_version,
                        ownership_lost=ownership_lost,
                        run=run,
                    )
                    return
                if pending_marker is not None:
                    if await self._fulfill_reject(
                        task_id,
                        acquired_version,
                        INTERRUPTED,
                        value=interrupted_value(self._codec, task_id),
                        ownership_lost=ownership_lost,
                        run=run,
                    ):
                        await self._close_marker(pending_marker)
                    logger.error(
                        "worker: effect interrupted task_id=%s marker=%s",
                        task_id,
                        pending_marker,
                    )
                    return
            await self._execute_attempt(
                task_id,
                acquired_version,
                fn,
                func_args,
                func_kwargs,
                retry_policy,
                next_marker,
                retry_attempt=retry_attempt,
                retry_scope=retry_scope,
                ownership_lost=ownership_lost,
                run=run,
                cancellation=cancellation,
            )
        finally:
            heartbeat_task.cancel()
            try:
                await heartbeat_task
            except (asyncio.CancelledError, Exception):
                pass
            cleanup_task = cancellation.cleanup_task
            if cleanup_task is not None and cleanup_task is not asyncio.current_task():
                try:
                    await cleanup_task
                except (asyncio.CancelledError, Exception):
                    pass
            if run is not None:
                self._finish_handler(run)

    async def _probe_inflight(self, task_id: str) -> tuple[int, str | None]:
        """Find the next in-flight marker index and the last marker if still pending."""
        n = 0
        last_pending: str | None = None
        while True:
            marker_id = f"{task_id}/inflight/{n}"
            try:
                marker = await _promise_get(self._network, marker_id)
            except Exception as e:
                if is_ambiguous_reply(e):
                    raise
                raise StoreUnavailableError(
                    f"in-flight probe failed at {marker_id}: {e}"
                ) from e
            if marker is None:
                return n, last_pending
            last_pending = marker_id if marker.is_pending else None
            n += 1

    async def _open_marker(self, task_id: str, index: int) -> str:
        marker_id = f"{task_id}/inflight/{index}"
        try:
            await _promise_create(
                self._network,
                self._codec,
                marker_id,
                NO_VALUE,
                tags={MARKER_TAG: INFLIGHT_MARKER},
                never_expires=True,
            )
        except Exception as e:
            if isinstance(e, ParentCanceledError):
                raise
            if is_ambiguous_reply(e):
                raise
            raise StoreUnavailableError(
                f"in-flight marker write failed at {marker_id}: {e}"
            ) from e
        return marker_id

    async def _close_marker(self, marker_id: str | None) -> None:
        if marker_id is not None:
            await _settle_promise(
                self._network, self._codec, marker_id, "resolved", NO_VALUE
            )

    async def _execute_attempt(
        self,
        task_id: str,
        version: int,
        fn: Callable,
        args: tuple,
        kwargs: dict,
        retry_policy: RetryPolicy,
        next_marker: int | None = None,
        *,
        retry_attempt: int = 0,
        retry_scope: RetryAttemptScope = "worker-local",
        ownership_lost: asyncio.Event | None = None,
        run: _HandlerRun | None = None,
        cancellation: CancellationState | None = None,
    ) -> None:
        cancellation = cancellation or CancellationState(task_id)
        engine = CoroutineEngine(
            network=self._network,
            codec=self._codec,
            registry=self._flat_registry(),
            task_id=task_id,
            pid=self._pid,
            dependencies=self._dependencies,
            worker_target=worker_address(self._group),
            non_idempotent=self._non_idempotent_refs(),
            lease=TaskLease(task_id, version),
            retry_attempt=retry_attempt,
            retry_attempt_scope=retry_scope,
            replay_tracker=run.replay if run is not None else None,
            cancellation=cancellation,
        )
        marker_id: str | None = None
        if next_marker is not None:
            try:
                marker_id = await self._open_marker(task_id, next_marker)
            except ParentCanceledError as exc:
                cancellation.observe(parent_id=exc.parent or None)
                return
            except StoreUnavailableError as exc:
                _log_request_failure(
                    logging.WARNING,
                    "worker: store unavailable, releasing task task_id=%s: %s",
                    task_id,
                    exc,
                    error=exc,
                )
                await self._release_task(
                    task_id, version, ownership_lost=ownership_lost, run=run
                )
                return
        try:
            result = await engine.run_unless_aborted(fn, args, kwargs)
        except RunCanceledError:
            return
        except NondeterminismError as exc:
            logger.error(
                "worker: nondeterminism, releasing task task_id=%s child_id=%s expected=%s found=%s",
                task_id,
                exc.child_id,
                exc.expected,
                exc.found,
            )
            await self._release_task(
                task_id, version, ownership_lost=ownership_lost, run=run
            )
            return
        except AttemptSuspendedError as exc:
            if run is not None:
                run.outcome = HandlerOutcome.SUSPENDED
                run.suspensions.record(task_id, version, self._clock())
            await self._close_marker(marker_id)
            logger.info("worker: attempt ended, %s", exc)
            return
        except SuspendRefusedError as exc:
            if exc.status == 409:
                if await self._discover_late_cancellation(
                    task_id, version, cancellation
                ):
                    return
                if ownership_lost is not None:
                    ownership_lost.set()
                _note_ownership_lost(run)
            logger.error("worker: stopping attempt task_id=%s: %s", task_id, exc)
            return
        except StoreUnavailableError as exc:
            _log_request_failure(
                logging.WARNING,
                "worker: store unavailable, releasing task task_id=%s: %s",
                task_id,
                exc,
                error=exc,
            )
            await self._release_task(
                task_id, version, ownership_lost=ownership_lost, run=run
            )
            return
        except ProtectionError as exc:
            if isinstance(exc, KeyNotFound) and not engine.new_effect_started:
                await self._close_marker(marker_id)
            await self._park_after_protection_error(task_id, exc, marker_id)
            logger.error(
                "worker: protected value unreadable, parking "
                "task_id=%s error=%s reason=%s",
                task_id,
                type(exc).__name__,
                exc.reason,
            )
            return
        except Exception as exc:
            if cancellation.canceled:
                return
            if is_ambiguous_reply(exc):
                logger.error(
                    "worker: unrecognized reply, stopping attempt without retry "
                    "task_id=%s: %s",
                    task_id,
                    exc,
                )
                return
            if engine.compensation_open:
                await self._end_open_compensation_attempt(task_id, marker_id, run)
                return
            try:
                await self._retry_or_reject(
                    task_id,
                    version,
                    retry_policy,
                    exc,
                    marker_id,
                    retry_attempt=retry_attempt,
                    retry_scope=retry_scope,
                    ownership_lost=ownership_lost,
                    run=run,
                    cancellation=cancellation,
                )
            except CompensationOpenError:
                await self._end_open_compensation_attempt(task_id, marker_id, run)
            except ProtectionError as protection_error:
                await self._park_after_protection_error(
                    task_id, protection_error, marker_id
                )
                logger.error(
                    "worker: protected failure write refused, parking "
                    "task_id=%s error=%s reason=%s",
                    task_id,
                    type(protection_error).__name__,
                    protection_error.reason,
                )
            return
        if cancellation.canceled:
            return
        if engine.settled_by_compensation:
            if run is not None:
                retained = engine.compensation_record
                status = (
                    retained.outcome
                    if retained is not None
                    else getattr(result, "status", None)
                )
                run.outcome = (
                    HandlerOutcome.COMPLETED
                    if status == "completed"
                    else HandlerOutcome.FAILED
                )
            await self._close_marker(marker_id)
            return
        if engine.compensation_open or (
            isinstance(result, CompensationRunResult) and result.record.outcome is None
        ):
            await self._end_open_compensation_attempt(task_id, marker_id, run)
            return
        try:
            if await self._fulfill_resolve(
                task_id,
                version,
                result,
                ownership_lost=ownership_lost,
                run=run,
                cancellation=cancellation,
            ):
                await self._close_marker(marker_id)
        except CompensationOpenError:
            await self._end_open_compensation_attempt(task_id, marker_id, run)
        except ProtectionError as exc:
            await self._park_after_protection_error(task_id, exc, marker_id)
            logger.error(
                "worker: protected result write refused, parking "
                "task_id=%s error=%s reason=%s",
                task_id,
                type(exc).__name__,
                exc.reason,
            )

    async def _end_open_compensation_attempt(
        self,
        task_id: str,
        marker_id: str | None,
        run: _HandlerRun | None,
    ) -> None:
        """End an attempt whose run has an open compensation record.

        The engine refuses root settlement while compensation is open, so the
        run stays pending and lease recovery redelivers it. Closing the marker
        lets the redelivery replay the compensation effect instead of treating
        the attempt as interrupted.
        """
        if run is not None:
            run.outcome = HandlerOutcome.SUSPENDED
        await self._close_marker(marker_id)
        logger.info(
            "worker: compensation open, leaving run pending task_id=%s", task_id
        )

    async def _retry_or_reject(
        self,
        task_id: str,
        version: int,
        retry_policy: RetryPolicy,
        exc: Exception,
        marker_id: str | None = None,
        *,
        retry_attempt: int = 0,
        retry_scope: RetryAttemptScope = "worker-local",
        ownership_lost: asyncio.Event | None = None,
        run: _HandlerRun | None = None,
        cancellation: CancellationState | None = None,
    ) -> None:
        if cancellation is not None and cancellation.canceled:
            return
        if isinstance(exc, PayloadTooLargeError):
            logger.error(
                "worker: payload too large, rejecting without retry "
                "task_id=%s operation=%s size=%s limit=%s limit_kind=%s",
                task_id,
                exc.operation,
                exc.size,
                exc.limit,
                exc.limit_kind,
            )
            if await self._fulfill_reject(
                task_id,
                version,
                f"{exc.operation} payload too large",
                value=_payload_too_large_failure(exc, self._codec, task_id),
                ownership_lost=ownership_lost,
                run=run,
                cancellation=cancellation,
            ):
                await self._close_marker(marker_id)
            return
        if retry_scope == "run-wide":
            self._failed_attempts.set_count(task_id, retry_attempt)
        attempt = self._failed_attempts.record_failure(task_id)
        delay = retry_policy.next(attempt)
        if delay is None:
            if getattr(self._codec, "protected", False):
                logger.error(
                    "worker: function exhausted retries task_id=%s attempt=%d",
                    task_id,
                    attempt,
                )
            else:
                logger.error(
                    "worker: function exhausted retries task_id=%s attempt=%d",
                    task_id,
                    attempt,
                    exc_info=exc,
                )
            if await self._fulfill_reject(
                task_id,
                version,
                (
                    type(exc).__name__
                    if getattr(self._codec, "protected", False)
                    else str(exc)
                ),
                failure=exc,
                ownership_lost=ownership_lost,
                run=run,
                cancellation=cancellation,
            ):
                await self._close_marker(marker_id)
            return
        if retry_scope == "run-wide":
            decision = TaskRetryDecision(
                policy_id=retry_policy_id(retry_policy),
                failure_class=classify_retry_failure(exc),
                retry_after=retry_after_ms(delay),
            )
            if getattr(self._codec, "protected", False):
                logger.warning(
                    "worker: function raised, committing retry in %dms "
                    "task_id=%s attempt=%d",
                    decision.retry_after,
                    task_id,
                    attempt,
                )
            else:
                logger.warning(
                    "worker: function raised, committing retry in %dms "
                    "task_id=%s attempt=%d: %s",
                    decision.retry_after,
                    task_id,
                    attempt,
                    exc,
                )
            await self._close_marker(marker_id)
            await self._release_task(
                task_id,
                version,
                retry=decision,
                ownership_lost=ownership_lost,
                run=run,
                cancellation=cancellation,
            )
            return
        if getattr(self._codec, "protected", False):
            logger.warning(
                "worker: function raised, retrying in %.2fs task_id=%s attempt=%d",
                delay,
                task_id,
                attempt,
            )
        else:
            logger.warning(
                "worker: function raised, retrying in %.2fs task_id=%s attempt=%d: %s",
                delay,
                task_id,
                attempt,
                exc,
            )
        await self._close_marker(marker_id)
        await asyncio.sleep(delay)
        await self._release_task(
            task_id,
            version,
            ownership_lost=ownership_lost,
            run=run,
            cancellation=cancellation,
        )

    async def _reject_retry_policy_mismatch(
        self,
        task_id: str,
        version: int,
        error: RetryPolicyMismatchError,
        *,
        ownership_lost: asyncio.Event | None = None,
        run: _HandlerRun | None = None,
    ) -> None:
        """Fail the run terminally instead of using an unknown budget."""
        self._failed_attempts.forget(task_id)
        payload = {
            "code": RETRY_POLICY_MISMATCH_CODE,
            "message": str(error),
            "expectedPolicyId": error.expected_policy_id,
            "providedPolicyId": error.provided_policy_id,
        }
        if getattr(self._codec, "protected", False):
            value = failure_with_context(
                self._codec,
                {
                    "name": "RetryPolicyMismatch",
                    "message": str(error),
                    "detail": payload,
                },
                error_kind=RETRY_POLICY_MISMATCH_CODE,
                promise_id=task_id,
                field="value",
            )
            logger.error("worker: retry policy mismatch, rejecting task_id=%s", task_id)
        else:
            encoded = self._codec.encode(payload)
            value = encoded.model_copy(
                update={"headers": {ERROR_HEADER: RETRY_POLICY_MISMATCH_CODE}}
            )
            logger.error("worker: %s; rejecting task_id=%s", error, task_id)
        await self._fulfill_reject(
            task_id,
            version,
            str(error),
            value=value,
            ownership_lost=ownership_lost,
            run=run,
        )

    async def _fulfill_resolve(
        self,
        task_id: str,
        version: int,
        value: Any,
        *,
        ownership_lost: asyncio.Event | None = None,
        run: _HandlerRun | None = None,
        cancellation: CancellationState | None = None,
    ) -> bool:
        """Settle the task as resolved; True only for a confirmed outcome."""
        settle = PromiseSettleData(
            id=task_id,
            state="resolved",
            value=encode_with_context(
                self._codec,
                value,
                promise_id=task_id,
                field="value",
                outcome="resolved",
            ),
        )
        if await self._fulfill(
            task_id,
            version,
            settle,
            ownership_lost=ownership_lost,
            run=run,
            cancellation=cancellation,
        ):
            logger.info("worker: fulfilled task_id=%s", task_id)
            return True
        return False

    async def _fulfill_reject(
        self,
        task_id: str,
        version: int,
        reason: Any,
        value: Value | None = None,
        *,
        failure: Any = NO_VALUE,
        ownership_lost: asyncio.Event | None = None,
        run: _HandlerRun | None = None,
        cancellation: CancellationState | None = None,
    ) -> bool:
        """Settle the task as rejected; True only for a confirmed outcome."""
        if value is not None:
            encoded = value
        elif getattr(self._codec, "protected", False):
            try:
                encoded = failure_with_context(
                    self._codec,
                    reason if failure is NO_VALUE else failure,
                    error_kind="application",
                    promise_id=task_id,
                    field="value",
                )
            except ProtectionError:
                raise
            except Exception:
                raise UnsupportedEnvelope(
                    "invalid_plaintext",
                    origin=getattr(self._codec, "origin", None),
                    field="value",
                    promise_id=task_id,
                ) from None
        else:
            encoded = self._codec.encode(reason)
        settle = PromiseSettleData(id=task_id, state="rejected", value=encoded)
        if await self._fulfill(
            task_id,
            version,
            settle,
            ownership_lost=ownership_lost,
            run=run,
            cancellation=cancellation,
        ):
            if getattr(self._codec, "protected", False):
                logger.info("worker: rejected task_id=%s", task_id)
            else:
                logger.info("worker: rejected task_id=%s reason=%s", task_id, reason)
            return True
        return False

    async def _fulfill(
        self,
        task_id: str,
        version: int,
        settle: PromiseSettleData,
        *,
        ownership_lost: asyncio.Event | None = None,
        run: _HandlerRun | None = None,
        cancellation: CancellationState | None = None,
    ) -> bool:
        """Send task.fulfill, releasing the task on a server fault or network failure.

        Returns True only when the server acknowledged the outcome.
        """
        if cancellation is not None and cancellation.canceled:
            return False
        # The server's `decode_task_fulfill` expects `action` to be a full
        # nested envelope `{kind, data}` (head defaults to empty per
        # protocol.rs `#[serde(default)]`). Sending the flat settle struct
        # produces a 400 from the real server.
        env = _make_envelope(
            "task.fulfill",
            {
                "id": task_id,
                "version": version,
                "action": {"kind": "promise.settle", "data": settle.to_dict()},
            },
        )
        try:
            await self._network.send(env)
        except PayloadTooLargeError as e:
            if _is_payload_too_large_failure(settle.value):
                self._failed_attempts.forget(task_id)
                logger.error(
                    "worker: minimal payload-too-large rejection also refused "
                    "task_id=%s: %s",
                    task_id,
                    e,
                )
                return False
            logger.error(
                "worker: settlement exceeded payload limit, rejecting "
                "task_id=%s operation=%s size=%s limit=%s limit_kind=%s",
                task_id,
                e.operation,
                e.size,
                e.limit,
                e.limit_kind,
            )
            self._failed_attempts.forget(task_id)
            return await self._fulfill_reject(
                task_id,
                version,
                f"{e.operation} payload too large",
                value=_payload_too_large_failure(e, self._codec, task_id),
                ownership_lost=ownership_lost,
                run=run,
                cancellation=cancellation,
            )
        except Exception as e:
            if isinstance(e, ServerError):
                from durable_nats_sdk.errors import compensation_error_from_reply

                compensation_error = compensation_error_from_reply(
                    e.status, "task.fulfill", e.data
                )
                if compensation_error is not None:
                    raise compensation_error from e
            if is_infrastructure_error(e):
                logger.debug(
                    "worker: task.fulfill failed, releasing task task_id=%s: %s",
                    task_id,
                    e,
                )
                await self._release_task(
                    task_id,
                    version,
                    ownership_lost=ownership_lost,
                    run=run,
                    cancellation=cancellation,
                )
                return False
            if is_fencing_conflict(e):
                if cancellation is not None and await self._discover_late_cancellation(
                    task_id, version, cancellation
                ):
                    return False
                if ownership_lost is not None:
                    ownership_lost.set()
                _note_ownership_lost(run)
                self._failed_attempts.forget(task_id)
                logger.warning(
                    "worker: task settlement refused, ownership lost task_id=%s",
                    task_id,
                )
                return False
            if isinstance(e, UnknownReplyError):
                self._failed_attempts.forget(task_id)
                logger.error(
                    "worker: unrecognized reply, stopping task settlement "
                    "without retry task_id=%s",
                    task_id,
                )
                return False
            if not isinstance(e, ServerError):
                raise
            logger.error(
                "worker: task.fulfill refused task_id=%s state=%s status=%d",
                task_id,
                settle.state,
                e.status,
            )
            self._failed_attempts.forget(task_id)
            return False
        self._failed_attempts.forget(task_id)
        if run is not None:
            run.outcome = (
                HandlerOutcome.COMPLETED
                if settle.state == "resolved"
                else HandlerOutcome.FAILED
            )
        return True

    async def _release_task(
        self,
        task_id: str,
        version: int,
        *,
        retry: TaskRetryDecision | None = None,
        ownership_lost: asyncio.Event | None = None,
        run: _HandlerRun | None = None,
        cancellation: CancellationState | None = None,
    ) -> None:
        if cancellation is not None and cancellation.canceled:
            return
        release = TaskReleaseData(id=task_id, version=version, retry=retry)
        env = _make_envelope("task.release", release.model_dump_wire())
        try:
            await self._network.send(env)
        except Exception as e:
            if not isinstance(e, ServerError) and not is_infrastructure_error(e):
                raise
            if retry is not None and is_retry_policy_mismatch(e):
                expected, provided = retry_policy_mismatch_ids(e)
                error = RetryPolicyMismatchError(
                    task_id,
                    version,
                    expected,
                    provided or retry.policy_id,
                    message=str(e),
                )
                await self._reject_retry_policy_mismatch(
                    task_id,
                    version,
                    error,
                    ownership_lost=ownership_lost,
                    run=run,
                )
                return
            if is_fencing_conflict(e):
                if cancellation is not None and await self._discover_late_cancellation(
                    task_id, version, cancellation
                ):
                    return
                if ownership_lost is not None:
                    ownership_lost.set()
                _note_ownership_lost(run)
                self._failed_attempts.forget(task_id)
                logger.warning(
                    "worker: task release refused, ownership lost task_id=%s",
                    task_id,
                )
                return
            if not is_infrastructure_error(e):
                self._failed_attempts.forget(task_id)
            _log_request_failure(
                logging.WARNING,
                "worker: task.release failed task_id=%s: %s",
                task_id,
                e,
                error=e,
            )
        if run is not None and run.outcome is None:
            run.outcome = HandlerOutcome.RELEASED


async def _heartbeat_loop(
    network: Network,
    pid: str,
    task_id: str,
    version: int,
    ttl_ms: int,
    *,
    stopping: asyncio.Event | None = None,
    ownership_lost: asyncio.Event | None = None,
    run: _HandlerRun | None = None,
    on_cancellations: Callable[[Any], Any] | None = None,
) -> None:
    """Send task.heartbeat every ttl_ms/2 milliseconds to renew the lease."""
    interval = (ttl_ms / 2) / 1000.0  # convert to seconds
    try:
        while True:
            if ownership_lost is None:
                await asyncio.sleep(interval)
            else:
                try:
                    await asyncio.wait_for(ownership_lost.wait(), timeout=interval)
                except TimeoutError:
                    pass
                if ownership_lost.is_set():
                    logger.debug(
                        "heartbeat stopped, ownership lost task_id=%s", task_id
                    )
                    break
            env = _make_envelope(
                "task.heartbeat",
                {
                    "pid": pid,
                    "tasks": [{"id": task_id, "version": version}],
                },
            )
            try:
                response = await network.send(env)
                logger.debug("heartbeat sent task_id=%s", task_id)
                if on_cancellations is not None:
                    response_data = getattr(response, "data", None)
                    if isinstance(response_data, dict):
                        notices = response_data.get("cancellations")
                        if notices:
                            callback_result = on_cancellations(notices)
                            if inspect.isawaitable(callback_result):
                                await callback_result
            except asyncio.CancelledError:
                raise
            except Exception as exc:
                task = asyncio.current_task()
                cancelling = task is not None and task.cancelling() > 0
                if cancelling or (stopping is not None and stopping.is_set()):
                    logger.debug("heartbeat stopped task_id=%s", task_id)
                elif is_fencing_conflict(exc):
                    if ownership_lost is not None:
                        ownership_lost.set()
                    _note_ownership_lost(run)
                    logger.warning(
                        "worker: heartbeat refused, ownership lost task_id=%s",
                        task_id,
                    )
                    break
                else:
                    _log_request_failure(
                        logging.WARNING,
                        "heartbeat failed task_id=%s",
                        task_id,
                        error=exc,
                        exc_info=True,
                    )
            task = asyncio.current_task()
            if task is not None and task.cancelling() > 0:
                break
    except asyncio.CancelledError:
        pass
