"""High-level `Client` for the durable-nats server.

Provides promise CRUD and a `Handle` for awaiting settled results.
`Handle.result()` uses a hybrid strategy: a push listener runs concurrently
with a polling loop so a lost fire-and-forget unblock can never cause a hang.
"""

from __future__ import annotations

import asyncio
import hashlib
import json
import logging
import math
import secrets
import uuid
from collections.abc import Iterable, Mapping
from contextlib import suppress
from typing import TYPE_CHECKING, Any, TypeVar

from durable_nats_sdk.actors import ActorClient, ActorWorker
from durable_nats_sdk.cancellation import Cancellations
from durable_nats_sdk.codec import (
    NO_VALUE,
    Codec,
    JsonCodec,
    ProtectedCodec,
    decode_with_context,
    encode_with_context,
    failure_with_context,
    is_lifecycle_settlement,
    protected_failure_summary,
)
from durable_nats_sdk.compensation import (
    CompensationActionInput,
    CompensationFailureInput,
    CompensationResolutionOutcome,
    CompensationResult,
    Compensations,
)
from durable_nats_sdk.connect_network import DEFAULT_CONNECT_BODY_LIMIT
from durable_nats_sdk.durable import is_interrupted
from durable_nats_sdk.errors import (
    CompensationError,
    EffectInterruptedError,
    ResultWaitTimeoutError,
    compensation_error_from_reply,
)
from durable_nats_sdk.events import OperationalEventObserver
from durable_nats_sdk.local_network import (
    DEFAULT_MAX_PENDING_TIMERS,
    DEFAULT_PAYLOAD_LIMIT,
    LocalClock,
    LocalNetwork,
)
from durable_nats_sdk.network import (
    LazyNatsNetwork,
    Network,
    ServerError,
    discover_engine,
    is_infrastructure_error,
    network_now_ms,
    worker_address,
    worker_subject,
)
from durable_nats_sdk.objects import DurableObject, ObjectHandle
from durable_nats_sdk.protection import PayloadProtection
from durable_nats_sdk.schedules import Schedules
from durable_nats_sdk.signals import Signals
from durable_nats_sdk.waits import Waits
from durable_nats_sdk.wire import (
    ENGINE_INFO_CAPABILITY,
    FUNCTION_VERSION_TAG,
    PYTHON_SDK_VERSION,
    VERSION,
    DurablePromise,
    EngineInfo,
    Envelope,
    Head,
    PromiseCreateData,
    PromiseGetData,
    PromiseSettleData,
    Value,
    normalize_function_version,
    split_function_reference,
)

if TYPE_CHECKING:
    from durable_nats_sdk.worker import Worker

logger = logging.getLogger(__name__)

PYTHON_CLIENT_VERSION = PYTHON_SDK_VERSION
PYTHON_CLIENT_REQUIRED_CAPABILITIES: frozenset[str] = frozenset()
PYTHON_CLIENT_OPTIONAL_CAPABILITIES: frozenset[str] = frozenset(
    {ENGINE_INFO_CAPABILITY}
)

# How long to wait between promise.get polls when waiting for a handle to settle
_POLL_INITIAL_DELAY = 0.5
_POLL_MAX_DELAY = 8.0
_POLL_BACKOFF_FACTOR = 2.0

# Default promise timeout: 24 hours in milliseconds
_DEFAULT_TIMEOUT_MS = 24 * 60 * 60 * 1000

# How often to re-send promise.register_listener to guard against dropped
# subscriptions. Tests may inject a shorter interval via Handle constructor.
_LISTENER_REREGISTER_INTERVAL = 60.0


def _coerce_protection(
    value: PayloadProtection | Mapping[str, Any] | None,
) -> PayloadProtection | None:
    if value is None:
        return None
    if isinstance(value, PayloadProtection):
        return value
    if isinstance(value, Mapping):
        return PayloadProtection.from_mapping(value)
    raise TypeError("payload_protection must be a PayloadProtection or mapping")


def _codec_for(origin: str, protection: PayloadProtection | None) -> Codec:
    if protection is None:
        return JsonCodec()
    return ProtectedCodec(origin, protection)


def _transport_origin(network: Network) -> str | None:
    """Return the routing origin exposed by a known transport wrapper."""
    current: Any = network
    seen: set[int] = set()
    while current is not None and id(current) not in seen:
        seen.add(id(current))
        origin = getattr(current, "_origin", None)
        if isinstance(origin, str):
            return origin
        current = getattr(current, "_inner", None)
    return None


def _make_envelope(kind: str, data: dict[str, Any]) -> Envelope:
    return Envelope(
        kind=kind,
        head=Head(corrId="", version=VERSION, **{"workflow:origin": ""}),
        data=data,
    )


def _resolve_start_reference(
    fn_name: str, version: str | int | None
) -> tuple[str, str | None]:
    name, reference_version = split_function_reference(fn_name)
    requested = normalize_function_version(version)
    if reference_version is not None:
        reference_version = normalize_function_version(reference_version)
        if requested is not None and requested != reference_version:
            raise ValueError("version option conflicts with the name@version reference")
        requested = reference_version
    return name, requested


class _ConnectionOwnership:
    """Tracks the connection a Client opened for its workers.

    The network closes when the last worker created by an SDK-connected
    client stops, or when the client itself closes. Application-supplied
    networks are never owned this way.
    """

    def __init__(self, network: Network) -> None:
        self._network = network
        self._workers = 0
        self._closed = False

    def retain_worker(self) -> None:
        self._workers += 1

    async def release_worker(self) -> None:
        if self._workers > 0:
            self._workers -= 1
        if self._workers == 0:
            await self.close()

    async def close(self) -> None:
        if self._closed:
            return
        self._closed = True
        await self._network.close()


class _WaitErrors:
    """First transport error observed during a bounded result wait."""

    __slots__ = ("first",)

    def __init__(self) -> None:
        self.first: BaseException | None = None

    def record(self, error: BaseException) -> None:
        if self.first is None:
            self.first = error


class Handle:
    """Represents a pending or settled promise.

    Call `await handle.result()` to block until the promise settles.

    The handle uses the generic `Network.subscribe` abstraction for the
    push path, so it works with both `NatsNetwork` and `LocalNetwork`.
    Polling is used as a fallback if subscribe raises.

    Parameters
    ----------
    reregister_interval:
        How often (in seconds) to re-send `promise.register_listener` to
        guard against dropped subscriptions. Defaults to 60 s; tests may
        inject a shorter value.
    """

    def __init__(
        self,
        promise_id: str,
        promises: Promises,
        reregister_interval: float = _LISTENER_REREGISTER_INTERVAL,
    ) -> None:
        self._promise_id = promise_id
        self._promises = promises
        self._reregister_interval = reregister_interval

    @property
    def id(self) -> str:
        return self._promise_id

    async def result(self, timeout: float | None = None) -> Any:
        """Wait for the promise to settle, then return the decoded value.

        Tries a push listener as a best-effort fast path while the polling loop
        always runs concurrently as the authoritative backstop; polling ensures
        a lost fire-and-forget unblock never causes a hang.

        ``timeout`` is an end-to-end deadline in seconds for this wait. It
        covers every poll and listener retry. When it expires,
        `ResultWaitTimeoutError` is raised and the durable run is left
        untouched. ``None`` keeps the wait open until the run settles or the
        caller cancels.

        Raises `ServerError` on server errors.
        Raises `ResultWaitTimeoutError` when ``timeout`` expires.
        Raises `EffectInterruptedError`, also a `ValueError` here, when the
        effect outcome is unknown.
        Raises `ValueError` for other rejected promises.
        """
        if timeout is not None:
            if (
                isinstance(timeout, bool)
                or not isinstance(timeout, (int, float))
                or not math.isfinite(timeout)
                or timeout < 0
            ):
                raise ValueError("result timeout must be a finite non-negative number")
            return await self._result_wait_deadline(float(timeout))
        return await self._result_wait()

    async def _result_wait(self) -> Any:
        listener_task: asyncio.Task[Any] | None = None
        poll_task: asyncio.Task[Any] | None = None
        try:
            listener_task = asyncio.create_task(self._result_push())
            poll_task = asyncio.create_task(self._result_poll())

            done, pending = await asyncio.wait(
                {listener_task, poll_task},
                return_when=asyncio.FIRST_COMPLETED,
            )

            for t in pending:
                t.cancel()
                try:
                    await t
                except (asyncio.CancelledError, Exception):
                    pass

            winner = next(iter(done))
            return winner.result()
        except (asyncio.CancelledError, Exception):
            if listener_task is not None and not listener_task.done():
                listener_task.cancel()
            if poll_task is not None and not poll_task.done():
                poll_task.cancel()
            if listener_task is not None and poll_task is not None:
                await asyncio.gather(listener_task, poll_task, return_exceptions=True)
            raise

    async def _result_wait_deadline(self, timeout: float) -> Any:
        loop = asyncio.get_running_loop()
        deadline = loop.time() + timeout
        errors = _WaitErrors()
        listener_task = asyncio.create_task(
            self._result_push(resilient=True, errors=errors)
        )
        poll_task = asyncio.create_task(
            self._result_poll(resilient=True, errors=errors, deadline=deadline)
        )
        tasks = {listener_task, poll_task}
        try:
            while True:
                remaining = deadline - loop.time()
                if remaining <= 0:
                    break
                done, pending = await asyncio.wait(
                    tasks,
                    timeout=remaining,
                    return_when=asyncio.FIRST_COMPLETED,
                )
                if not done:
                    break
                tasks = pending
                for finished in done:
                    if finished.cancelled():
                        continue
                    exc = finished.exception()
                    if exc is None:
                        return finished.result()
                    # Both waiters record transport failures themselves, so
                    # anything that escapes is the run's own answer.
                    raise exc
                if not tasks:
                    break
            raise ResultWaitTimeoutError(self._promise_id, timeout, errors.first)
        finally:
            for task in (listener_task, poll_task):
                if not task.done():
                    task.cancel()
            await asyncio.gather(listener_task, poll_task, return_exceptions=True)

    async def _result_push(
        self, *, resilient: bool = False, errors: _WaitErrors | None = None
    ) -> Any:
        """Push listener path; the poll loop always runs concurrently as backstop."""
        network = self._promises._network
        inbox = self._promises._listener_inbox(self._promise_id)
        try:
            sub = await network.subscribe(inbox)
        except Exception as exc:
            # If subscribe is unsupported, park this coroutine until cancelled
            # so the poll loop wins.
            if errors is not None:
                errors.record(exc)
            await asyncio.get_event_loop().create_future()
            raise  # unreachable, satisfies type checker

        from durable_nats_sdk.connect_network import ConnectNetwork as _Connect
        from durable_nats_sdk.network import LazyNatsNetwork as _LazyNats
        from durable_nats_sdk.network import NatsNetwork as _Nats

        _nats_backed = isinstance(network, (_Nats, _LazyNats)) or (
            isinstance(network, _Connect)
            and isinstance(network._inner, (_Nats, _LazyNats))
        )
        address = f"nats://{inbox}" if _nats_backed else inbox

        done_event: asyncio.Event = asyncio.Event()

        async def _reregister_loop() -> None:
            while not done_event.is_set():
                env = _make_envelope(
                    "promise.register_listener",
                    {"awaited": self._promise_id, "address": address},
                )
                try:
                    resp = await network.send(env)
                    # If the registration response already carries a settled
                    # promise, return immediately without waiting for the push.
                    promise_data = resp.data.get("promise") if resp.data else None
                    if promise_data is not None:
                        promise = DurablePromise.model_validate(promise_data)
                        if promise.is_settled:
                            done_event.set()
                except Exception as exc:
                    if errors is None:
                        raise
                    errors.record(exc)
                try:
                    await asyncio.wait_for(
                        asyncio.shield(done_event.wait()),
                        timeout=self._reregister_interval,
                    )
                except TimeoutError:
                    continue

        reregister_task = asyncio.create_task(_reregister_loop())
        try:
            async for msg in sub.messages:
                try:
                    data = json.loads(msg.data)
                except (json.JSONDecodeError, ValueError):
                    continue
                promise_data = data.get("data", {}).get("promise")
                if promise_data is None:
                    continue
                try:
                    promise = DurablePromise.model_validate(promise_data)
                except Exception:
                    continue
                done_event.set()
                return _decode_promise_result(promise, self._promises._codec)
            raise RuntimeError("subscribe iterator exhausted without unblock")
        except asyncio.CancelledError:
            raise
        except Exception as exc:
            if not resilient:
                raise
            if errors is not None:
                errors.record(exc)
            await asyncio.Event().wait()
        finally:
            done_event.set()
            reregister_task.cancel()
            try:
                await reregister_task
            except (asyncio.CancelledError, Exception):
                pass
            await sub.unsubscribe()

    async def _result_poll(
        self,
        *,
        resilient: bool = False,
        errors: _WaitErrors | None = None,
        deadline: float | None = None,
    ) -> Any:
        # Polling is the authoritative backstop: a missing push must never hang.
        delay = _POLL_INITIAL_DELAY
        while True:
            try:
                promise = await self._promises.get(self._promise_id)
            except Exception as exc:
                if not resilient or not is_infrastructure_error(exc):
                    raise
                if errors is not None:
                    errors.record(exc)
            else:
                if promise.is_settled:
                    return _decode_promise_result(promise, self._promises._codec)
            sleep_for = delay
            if resilient and deadline is not None:
                remaining = deadline - asyncio.get_running_loop().time()
                if remaining <= 0:
                    await asyncio.Event().wait()
                sleep_for = min(delay, max(0.0, remaining))
            await asyncio.sleep(sleep_for)
            delay = min(delay * _POLL_BACKOFF_FACTOR, _POLL_MAX_DELAY)


class _InterruptedResultError(EffectInterruptedError, ValueError):
    """Preserve the result API's existing ValueError catch contract."""


def _decode_promise_result(promise: DurablePromise, codec: Codec) -> Any:
    codec.validate_tags(promise.tags)
    if promise.is_resolved:
        return decode_with_context(
            codec,
            promise.value,
            promise_id=promise.id,
            field="value",
            outcome="resolved",
        )
    if is_lifecycle_settlement(promise.state, promise.value):
        raise ValueError("promise rejected: None")
    if getattr(codec, "protected", False):
        reason = decode_with_context(
            codec,
            promise.value,
            promise_id=promise.id,
            field="value",
            outcome="rejected",
        )
        if promise.state == "rejected" and is_interrupted(promise):
            raise _InterruptedResultError(promise.id)
        raise ValueError(f"promise rejected: {protected_failure_summary(reason)}")
    if promise.state == "rejected" and is_interrupted(promise):
        raise _InterruptedResultError(promise.id)
    reason = decode_with_context(
        codec,
        promise.value,
        promise_id=promise.id,
        field="value",
        outcome="rejected",
    )
    raise ValueError(f"promise rejected: {reason}")


def _encode_optional(
    codec: Codec,
    value: Any,
    *,
    promise_id: str,
    field: str,
    outcome: str | None = None,
) -> Value:
    if value is NO_VALUE:
        value = None
    if value is None and not getattr(codec, "protected", False):
        return Value()
    return encode_with_context(
        codec,
        value,
        promise_id=promise_id,
        field=field,
        outcome=outcome,
    )


def _reject_value(codec: Codec, reason: Any, promise_id: str) -> Value:
    if reason is NO_VALUE:
        if not getattr(codec, "protected", False):
            return Value()
        reason = None
    if reason is None and not getattr(codec, "protected", False):
        return Value()
    if getattr(codec, "protected", False):
        return failure_with_context(
            codec,
            reason,
            error_kind="application",
            promise_id=promise_id,
            field="value",
        )
    return codec.encode(reason)


class Promises:
    """Namespace for promise operations."""

    def __init__(self, network: Network, codec: Codec) -> None:
        self._network = network
        self._codec = codec
        self._listener_prefix = f"_INBOX.durable.{secrets.token_hex(8)}"

    def _listener_inbox(self, promise_id: str) -> str:
        """Stable push address for one client and promise.

        The engine deduplicates listener registrations by address, so
        repeated waits for the same pending run do not accumulate distinct
        listener addresses. The per-client prefix keeps concurrent clients
        apart; the digest keeps the subject bounded and NATS-safe.
        """
        digest = hashlib.sha256(promise_id.encode()).hexdigest()[:32]
        return f"{self._listener_prefix}.{digest}"

    async def create(
        self,
        id: str,
        param: Any = NO_VALUE,
        tags: dict[str, str] | None = None,
        timeout_ms: int | None = None,
    ) -> DurablePromise:
        """Create a new durable promise."""
        self._codec.validate_tags(tags)
        encoded_param = _encode_optional(
            self._codec, param, promise_id=id, field="param"
        )
        timeout_at = network_now_ms(self._network) + (
            timeout_ms if timeout_ms is not None else _DEFAULT_TIMEOUT_MS
        )

        return await self._create_data(
            PromiseCreateData(
                id=id,
                timeoutAt=timeout_at,
                param=encoded_param,
                tags=tags or {},
            )
        )

    async def _create_data(self, create_data: PromiseCreateData) -> DurablePromise:
        """Create a promise from an already-built wire request."""
        self._codec.validate_tags(create_data.tags)
        env = _make_envelope("promise.create", create_data.to_dict())
        resp = await self._network.send(env)
        return DurablePromise.model_validate(resp.data["promise"])

    async def get(self, id: str) -> DurablePromise:
        """Retrieve a promise by id."""
        data = PromiseGetData(id=id)
        env = _make_envelope("promise.get", {"id": data.id})
        resp = await self._network.send(env)
        return DurablePromise.model_validate(resp.data["promise"])

    async def resolve(self, id: str, value: Any = NO_VALUE) -> DurablePromise:
        """Resolve a promise with a value."""
        encoded_value = _encode_optional(
            self._codec, value, promise_id=id, field="value", outcome="resolved"
        )
        settle = PromiseSettleData(id=id, state="resolved", value=encoded_value)
        env = _make_envelope("promise.settle", settle.to_dict())
        try:
            resp = await self._network.send(env)
        except ServerError as exc:
            if isinstance(exc, CompensationError):
                raise
            mapped = compensation_error_from_reply(
                exc.status, "promise.settle", exc.data
            )
            if mapped is not None:
                raise mapped from exc
            raise
        return DurablePromise.model_validate(resp.data["promise"])

    async def reject(self, id: str, reason: Any = NO_VALUE) -> DurablePromise:
        """Reject a promise with a reason."""
        encoded_value = _reject_value(self._codec, reason, id)
        settle = PromiseSettleData(id=id, state="rejected", value=encoded_value)
        env = _make_envelope("promise.settle", settle.to_dict())
        try:
            resp = await self._network.send(env)
        except ServerError as exc:
            if isinstance(exc, CompensationError):
                raise
            mapped = compensation_error_from_reply(
                exc.status, "promise.settle", exc.data
            )
            if mapped is not None:
                raise mapped from exc
            raise
        return DurablePromise.model_validate(resp.data["promise"])

    async def register_callback(self, awaited_id: str, awaiter_id: str) -> None:
        """Register a callback so that when `awaited_id` settles, `awaiter_id`
        receives an execute push.

        This is a direct path that does not require entering a task suspension.
        The server (or LocalNetwork) will push an execute message to the awaiter
        task's registered target address when the awaited promise settles.
        """
        env = _make_envelope(
            "promise.register_callback",
            {"awaited": awaited_id, "awaiter": awaiter_id},
        )
        await self._network.send(env)

    def handle(
        self,
        promise_id: str,
        reregister_interval: float = _LISTENER_REREGISTER_INTERVAL,
    ) -> Handle:
        """Return a `Handle` for polling/pushing an existing promise.

        Parameters
        ----------
        reregister_interval:
            Override the listener re-registration interval (seconds).
            Useful in tests to avoid waiting 60 s.
        """
        return Handle(promise_id, self, reregister_interval=reregister_interval)


class Workflows:
    """Namespace for workflow operations on `Client`.

    Accessed as ``client.workflows``.
    """

    def __init__(self, client: Client) -> None:
        self._client = client

    async def start(
        self,
        id: str,
        fn_name: str,
        args: list[Any] | None = None,
        *,
        version: str | int | None = None,
    ) -> Handle:
        """Start a workflow instance and return a Handle.

        Creates a durable promise tagged with the routing metadata needed for the
        server to dispatch an ``execute`` message to a registered worker.

        Parameters
        ----------
        id:
            Unique workflow instance ID (promise ID).
        fn_name:
            Name of the function registered with ``worker.register``.
        args:
            Positional arguments forwarded to the function. Defaults to ``[]``.
        version:
            Deployment version token. A plain name is legacy; a versioned run is
            routed to workers that declare the same function and version.
        """
        name, requested_version = _resolve_start_reference(fn_name, version)
        resolved_args = args or []
        param_func = (
            name if requested_version is None else f"{name}@{requested_version}"
        )
        param = {"func": param_func, "args": resolved_args, "kwargs": {}}
        target = worker_address(self._client._group)
        tags = {
            "workflow:fn": name,
            "workflow:target": target,
        }
        if requested_version is not None:
            tags[FUNCTION_VERSION_TAG] = requested_version
        await self._client.promises.create(
            id=id,
            param=param,
            tags=tags,
        )
        return self._client.promises.handle(id)

    async def get(self, id: str) -> DurablePromise:
        """Fetch the current state of a workflow instance by ID."""
        return await self._client.promises.get(id)


_ObjectState = TypeVar("_ObjectState")


class Client:
    """Main entry point for the durable-nats Python SDK.

    Usage (networked)::

        async with await Client.connect(
            "nats://localhost:4222",
            "http://localhost:8080",
            group="my-worker",
        ) as client:
            handle = await client.workflows.start("my-workflow-id", "my_fn", [arg1])
            result = await handle.result()

    Usage (local, no NATS)::

        async with Client.local(group="test") as client:
            worker = client.worker()
            worker.register("add", add_fn)
            ...
    """

    def __init__(
        self,
        network: Network,
        group: str,
        pid: str,
        *,
        payload_protection: PayloadProtection | Mapping[str, Any] | None = None,
    ) -> None:
        self._network = network
        self._group = group
        self._pid = pid
        self._origin = group
        self._payload_protection = _coerce_protection(payload_protection)
        self._codec = _codec_for(self._origin, self._payload_protection)
        if self._payload_protection is not None:
            transport_origin = _transport_origin(network)
            if transport_origin is not None and transport_origin != self._origin:
                raise ValueError(
                    f"payload protection origin {self._origin!r} does not "
                    f"match transport origin {transport_origin!r}"
                )
        self.promises = Promises(network, self._codec)
        self.schedules = Schedules(network, self._codec)
        self.signals = Signals(network, self._codec)
        self.cancellations = Cancellations(network)
        self.compensations = Compensations(network, self._codec)
        self._dependencies: dict[str, Any] = {}
        self._ownership: _ConnectionOwnership | None = None

    @classmethod
    async def connect(
        cls,
        nats_url: str,
        http_url: str,
        group: str = "default",
        pid: str | None = None,
        request_timeout: float = 30.0,
        body_limit: int = DEFAULT_CONNECT_BODY_LIMIT,
        payload_protection: PayloadProtection | Mapping[str, Any] | None = None,
    ) -> Client:
        """Connect to a durable-nats server and return a `Client` instance.

        Requests travel over HTTP via Connect-RPC (`http_url`). Work delivery
        (execute/unblock subscriptions) and debug.* fallback requests travel
        over NATS (`nats_url`). ``body_limit`` is the encoded HTTP request
        body ceiling checked before a request is sent.
        """
        from durable_nats_sdk.connect_network import ConnectNetwork

        resolved_pid = pid if pid is not None else str(uuid.uuid4())
        nats_network = LazyNatsNetwork(nats_url, origin=group)
        network: Network = ConnectNetwork.wrap(
            nats_network, http_url, request_timeout, body_limit
        )
        try:
            client = cls(
                network,
                group,
                resolved_pid,
                payload_protection=payload_protection,
            )
        except BaseException:
            with suppress(Exception):
                await network.close()
            raise
        client._ownership = _ConnectionOwnership(network)
        return client

    @classmethod
    def local(
        cls,
        group: str = "default",
        pid: str | None = None,
        *,
        clock: LocalClock | None = None,
        payload_limit: int | None = DEFAULT_PAYLOAD_LIMIT,
        max_pending_timers: int = DEFAULT_MAX_PENDING_TIMERS,
        retry_accounting: bool = False,
        payload_protection: PayloadProtection | Mapping[str, Any] | None = None,
    ) -> Client:
        """Create a Client instance backed by the in-process `LocalNetwork`.

        No NATS connection required. Suitable for unit tests.

        ``clock`` accepts a `LocalClock`, such as `ManualClock`, for
        deterministic timers. ``payload_limit`` mirrors the engine's state
        budget, and ``max_pending_timers`` bounds outstanding local timers.
        ``retry_accounting`` emulates the engine's run-wide retry envelope;
        it is disabled by default so the local backend reports the same
        typed capability gap as an older engine.

        Usage::

            async with Client.local(group="test") as client:
                ...
        """
        resolved_pid = pid if pid is not None else str(uuid.uuid4())
        network = LocalNetwork(
            clock=clock,
            payload_limit=payload_limit,
            max_pending_timers=max_pending_timers,
            retry_accounting=retry_accounting,
        )
        return cls(
            network,
            group,
            resolved_pid,
            payload_protection=payload_protection,
        )

    def actor(self, name: str) -> ActorClient:
        """Submit, inspect and cancel durable invocations for this object name."""
        return ActorClient(
            self._network, name, codec=self._codec,
            workflow_target=worker_address(self._group),
        )

    def actor_worker(
        self, name: str, initial_state: _ObjectState, *, lease_ms: int = 30_000
    ) -> ActorWorker[_ObjectState]:
        """Create a worker for registered actor methods in this client's origin."""
        return ActorWorker(
            self._network, name, initial_state, lease_ms=lease_ms, codec=self._codec,
            workflow_target=worker_address(self._group),
        )

    def object(
        self, definition: DurableObject[_ObjectState], key: str
    ) -> ObjectHandle[_ObjectState]:
        """Bind application state to one key in this client's origin."""
        return ObjectHandle(self._network, definition, key, self._codec)

    def with_dependency(self, key: str, value: Any) -> Client:
        """Register a dependency available via `ctx.get_dependency(key)`.

        Returns self for chaining.
        """
        self._dependencies[key] = value
        return self

    def worker(
        self,
        max_concurrency: int | None = None,
        *,
        required_capabilities: Iterable[str] | None = None,
        optional_capabilities: Iterable[str] | None = None,
        event_observer: OperationalEventObserver | None = None,
        cleanup_timeout: float = 10.0,
    ) -> Worker:
        """Create a `Worker` bound to this Client instance.

        ``max_concurrency`` bounds active handlers in this worker process.
        Additional deliveries remain held until a running handler finishes.

        Capability requirements are opt-in. When configured, the worker checks
        the responding engine before subscribing for deliveries.

        ``event_observer`` receives typed operational events on a dedicated
        dispatcher thread. The default is no observer and no event work.

        ``cleanup_timeout`` bounds a cancellation cleanup hook in seconds.
        The default is 10 seconds.
        """
        from durable_nats_sdk.worker import Worker

        w = Worker(
            network=self._network,
            group=self._group,
            pid=self._pid,
            dependencies=self._dependencies,
            max_concurrency=max_concurrency,
            required_capabilities=required_capabilities,
            optional_capabilities=optional_capabilities,
            event_observer=event_observer,
            cleanup_timeout=cleanup_timeout,
            codec=self._codec,
        )
        if self._ownership is not None:
            self._ownership.retain_worker()
            w._connection_owner = self._ownership
            w._owns_connection = True
        return w

    async def begin_compensation(
        self,
        id: str,
        *,
        pid: str,
        version: int,
        original_failure: CompensationFailureInput,
        actions: list[CompensationActionInput],
        record_version: int = 1,
    ) -> CompensationResult:
        """Declare a compensation plan for an acquired run."""
        return await self.compensations.begin(
            id,
            pid=pid,
            version=version,
            original_failure=original_failure,
            actions=actions,
            record_version=record_version,
        )

    async def report_compensation_action(
        self, id: str, **kwargs: Any
    ) -> CompensationResult:
        """Report a compensation action start, outcome, or wait."""
        return await self.compensations.report_action(id, **kwargs)

    async def open_compensation_intervention(
        self, id: str, **kwargs: Any
    ) -> CompensationResult:
        """Open a structured intervention for a compensation action."""
        return await self.compensations.open_intervention(id, **kwargs)

    async def get_compensation(self, id: str) -> CompensationResult:
        """Read the durable compensation record and root promise."""
        return await self.compensations.get(id)

    async def resolve_compensation(
        self,
        id: str,
        *,
        action_id: str,
        resolution: str,
        evidence: str | None = None,
        action_outcome: CompensationResolutionOutcome | None = None,
    ) -> Any:
        """Resolve an open compensation intervention as the operator."""
        return await self.compensations.resolve(
            id,
            action_id=action_id,
            resolution=resolution,
            evidence=evidence,
            action_outcome=action_outcome,
        )

    async def engine_info(self) -> EngineInfo:
        """Return capabilities of the engine instance that answers."""
        return await discover_engine(self._network)

    @property
    def workflows(self) -> Workflows:
        """Namespace for workflow operations (start, get)."""
        return Workflows(self)

    @property
    def waits(self) -> Waits:
        """Namespace for one-time external waits (resolve, reject, get)."""
        return Waits(self.promises)

    @property
    def worker_subject(self) -> str:
        """The NATS subject workers in this group subscribe to."""
        return worker_subject(self._group)

    @property
    def worker_address(self) -> str:
        """The ``nats://`` address used as ``workflow:target`` tag value."""
        return worker_address(self._group)

    async def close(self) -> None:
        """Tear down the network connection."""
        if self._ownership is not None:
            await self._ownership.close()
        else:
            await self._network.close()

    async def __aenter__(self) -> Client:
        return self

    async def __aexit__(self, *_: object) -> None:
        await self.close()
