"""Network abstraction for durable-nats.

`NatsNetwork` implements the wire transport described in cmd/client.rs:
- Publish requests to the bounded origin subject returned by `publish_subject`
- Include `Workflow-Reply-To` header with a managed inbox subject
- Receive the reply on that inbox
"""

from __future__ import annotations

import asyncio
import base64
import hashlib
import logging
import secrets
import time
from abc import ABC, abstractmethod
from collections.abc import Callable
from typing import Any

import httpx
import nats
import nats.aio.client
import nats.errors

from durable_nats_sdk.errors import (
    RETRY_POLICY_MISMATCH_CODE,
    task_error_data_from_message,
    EngineIncompatibleError,
    EngineUnavailableError,
    PayloadTooLargeError,
    ServerError,
    cancellation_error_from_reply,
    payload_too_large_from_state_reply,
)
from durable_nats_sdk.wire import (
    ENGINE_INFO_KIND,
    VERSION,
    EngineInfo,
    Envelope,
    Head,
    ResponseEnvelope,
    normalize_function_version,
)

logger = logging.getLogger(__name__)

SUBJECT_PREFIX = "workflow.requests"
REQUEST_TIMEOUT_SECS = 30


def network_now_ms(network: Network) -> int:
    """Current time from a network's clock, or the system clock.

    The local backend exposes its controllable clock; transports do not.
    """
    clock = getattr(network, "clock", None)
    if clock is not None:
        return int(clock.now_ms())
    return int(time.time() * 1000)

# Engine error statuses this SDK revision understands. A status outside this
# set is an unknown reply, not an infrastructure failure.
_KNOWN_ERROR_STATUSES = frozenset(
    {400, 401, 403, 404, 408, 409, 410, 422, 429, 500, 501, 503}
)

# Header the NATS client library sets on a status-only message such as
# "no responders". The key is case sensitive.
_NATS_STATUS_HEADER = "Status"
_NATS_NO_RESPONDERS_STATUS = "503"


def _b64url_nopad(s: str) -> str:
    """Base64-url encode with no padding, matching Rust's URL_SAFE_NO_PAD."""
    return base64.urlsafe_b64encode(s.encode()).rstrip(b"=").decode()


def publish_subject(origin: str) -> str:
    """Returns the NATS subject for requests from `origin`.

    Mirrors stream.rs `publish_subject`.
    """
    token = _b64url_nopad(origin) if len(origin.encode()) <= 1024 else f"h1={_subject_digest(origin)}"
    return f"{SUBJECT_PREFIX}.{token}"


def _subject_digest(value: str) -> str:
    return base64.urlsafe_b64encode(hashlib.sha256(value.encode()).digest()).rstrip(b"=").decode()


def worker_subject(group: str) -> str:
    """The NATS subject workers in a group subscribe to for execute messages.

    Deliberately outside the engine's `workflow.requests.*` stream space so
    worker traffic is never ingested by the engine's own JetStream consumers.
    """
    token = group if len(group.encode()) <= 1024 and not group.startswith("w1=") else f"w1={_subject_digest(group)}"
    return f"workers.{_worker_subject_token(token)}"


def _worker_subject_token(token: str) -> str:
    """Encode a group token for use as both a NATS subject and URL authority.

    Only characters that would end or split the URL authority, or turn the
    subject into a wildcard, are percent-encoded, together with ``%`` so the
    mapping stays one-to-one. Every other character stays literal, so groups
    that already routed keep the subject other SDKs and older workers use.
    """
    encoded: list[str] = []
    for char in token:
        if char in _WORKER_TOKEN_ESCAPED or char.isspace() or ord(char) < 0x20 or ord(char) == 0x7F:
            encoded.extend(f"%{byte:02X}" for byte in char.encode("utf-8"))
        else:
            encoded.append(char)
    return "".join(encoded)


_WORKER_TOKEN_ESCAPED = frozenset('%#/:<>?@[\\]^|*')


def worker_address(group: str) -> str:
    """The `nats://` address used as the `workflow:target` tag value."""
    return f"nats://{worker_subject(group)}"


def versioned_worker_subject(group: str, version: str | int) -> str:
    """The execute subject for one deployment function version."""
    token = normalize_function_version(version)
    assert token is not None
    return f"{worker_subject(group)}.{token}"


def versioned_queue_group(function: str, version: str | int) -> str:
    """The queue group a worker joins for one function version."""
    token = normalize_function_version(version)
    assert token is not None
    return f"{function}.{token}"


def publish_address(origin: str) -> str:
    """Returns the `nats://` address form for the worker registration tag.

    Mirrors stream.rs `publish_address`.
    """
    return f"nats://{publish_subject(origin)}"


def new_corr_id() -> str:
    """Generate a 32-hex-char correlation ID.

    Mirrors cmd/client.rs `new_client_corr_id`: 16 random bytes, hex-encoded
    without separators (unlike the dashed form in protocol.rs `new_corr_id`).
    """
    return secrets.token_hex(16)


class Network(ABC):
    """Abstract network transport."""

    @abstractmethod
    async def send(self, envelope: Envelope) -> ResponseEnvelope:
        """Send a request envelope and return the response."""

    @abstractmethod
    async def subscribe(self, subject: str, queue_group: str | None = None):
        """Subscribe to a subject and return an async iterator of raw bytes."""

    @abstractmethod
    async def close(self) -> None:
        """Tear down the connection."""

    @property
    def delivery_state(self) -> str | None:
        """Transport-level delivery state when the network can report it.

        Values are ``connected``, ``disconnected``, ``connecting`` or
        ``closed``. Custom networks may leave this as None and let the
        worker rely on subscription lifecycle instead.
        """
        return None

    def add_connection_listener(self, callback: Callable[[str], None]) -> None:
        """Register a delivery-state listener when the transport supports it."""
        return None

    def _remove_connection_listener(self, callback: Callable[[str], None]) -> None:
        """Remove a previously registered delivery-state listener."""

    async def wait_for_promise(self, promise_id: str, delay: float = 0.0) -> None:
        """Wait for a settlement notification when the transport has one.

        Transports without push settlement notification poll after ``delay``
        seconds; the local backend overrides this with a state event.
        """
        await asyncio.sleep(delay)


class _ConnectionTracker:
    """Holds the last NATS connection state and notifies listeners on change."""

    def __init__(self, state: str) -> None:
        self.state = state
        self._listeners: list[Callable[[str], None]] = []

    def add_listener(self, callback: Callable[[str], None]) -> None:
        self._listeners.append(callback)

    def remove_listener(self, callback: Callable[[str], None]) -> None:
        try:
            self._listeners.remove(callback)
        except ValueError:
            pass

    def set(self, state: str) -> None:
        if state == self.state:
            return
        self.state = state
        for callback in tuple(self._listeners):
            try:
                callback(state)
            except Exception:
                logger.debug("connection listener failed", exc_info=True)


def _chain_callback(existing: Any, callback: Callable[[], Any]) -> Callable[[], Any]:
    if existing is None:
        return callback

    async def chained() -> None:
        try:
            await existing()
        finally:
            await callback()

    return chained


def _install_nats_connection_tracking(
    nc: nats.aio.client.Client, tracker: _ConnectionTracker
) -> None:
    """Chain readiness tracking onto the NATS client's lifecycle callbacks.

    nats-py only accepts callbacks at connect time. An application-owned
    connection may already have its own callbacks, so wrap them instead of
    replacing them.
    """
    if getattr(nc, "_durable_nats_connection_tracked", False):
        return

    async def disconnected() -> None:
        tracker.set("disconnected")

    async def reconnected() -> None:
        tracker.set("connected")

    async def closed() -> None:
        tracker.set("closed")

    for attribute, callback in (
        ("_disconnected_cb", disconnected),
        ("_reconnected_cb", reconnected),
        ("_closed_cb", closed),
    ):
        existing = getattr(nc, attribute, None)
        setattr(nc, attribute, _chain_callback(existing, callback))
    try:
        setattr(nc, "_durable_nats_connection_tracked", True)
    except Exception:
        pass


def _nats_connection_state(nc: nats.aio.client.Client) -> str:
    if getattr(nc, "is_closed", False):
        return "closed"
    if getattr(nc, "is_reconnecting", False):
        return "disconnected"
    return "connected"


def _nats_headers_size(headers: dict[str, str]) -> int:
    """Byte length of the header block nats-py serializes for an HPUB."""
    size = len(b"NATS/1.0\r\n")
    for key, value in headers.items():
        size += len(key.encode()) + len(b": ") + len(value.encode()) + len(b"\r\n")
    return size + len(b"\r\n")


class NatsNetwork(Network):
    """NATS-backed transport.

    Uses `nats-py` (nats.aio.client). Each `send` call creates a one-shot inbox
    subscription, publishes with the `Workflow-Reply-To` header, then waits for
    the reply -- matching the pattern in cmd/client.rs `send()`.
    """

    def __init__(self, nc: nats.aio.client.Client, origin: str) -> None:
        self._nc = nc
        self._origin = origin
        self._connection = _ConnectionTracker(_nats_connection_state(nc))
        _install_nats_connection_tracking(nc, self._connection)

    @classmethod
    async def connect(cls, url: str, origin: str) -> "NatsNetwork":
        nc = await nats.connect(servers=[url])
        return cls(nc, origin)

    @property
    def delivery_state(self) -> str:
        return self._connection.state

    def add_connection_listener(self, callback: Callable[[str], None]) -> None:
        self._connection.add_listener(callback)

    def _remove_connection_listener(self, callback: Callable[[str], None]) -> None:
        self._connection.remove_listener(callback)

    async def send(self, envelope: Envelope) -> ResponseEnvelope:
        import json

        inbox = self._nc.new_inbox()
        sub = await self._nc.subscribe(inbox)
        try:
            envelope.head.corr_id = new_corr_id()
            envelope.head.version = VERSION
            envelope.head.origin = self._origin

            payload = envelope.to_bytes()
            subject = publish_subject(self._origin)

            headers = {"Workflow-Reply-To": inbox}

            # The server measures the HPUB body (serialized headers plus
            # payload) against max_payload. nats-py's own guard counts the
            # payload only, so a request that passes it can still be dropped.
            size = len(payload) + _nats_headers_size(headers)
            limit = getattr(self._nc, "max_payload", None)
            if (
                isinstance(limit, int)
                and not isinstance(limit, bool)
                and limit >= 0
                and size > limit
            ):
                raise PayloadTooLargeError(
                    envelope.kind,
                    size=size,
                    limit=limit,
                    limit_kind="transport",
                    status=400,
                )

            await self._nc.publish(subject, payload, headers=headers)

            try:
                msg = await asyncio.wait_for(sub.next_msg(), timeout=REQUEST_TIMEOUT_SECS)
            except asyncio.TimeoutError:
                raise TimeoutError(f"no reply after {REQUEST_TIMEOUT_SECS}s on inbox {inbox}")

            try:
                resp = ResponseEnvelope.model_validate(json.loads(msg.data))
            except ValueError as exc:
                headers = getattr(msg, "headers", None) or {}
                no_responders = headers.get(_NATS_STATUS_HEADER) == _NATS_NO_RESPONDERS_STATUS
                raise MalformedReplyError(
                    f"unparseable reply on inbox {inbox}: {exc}",
                    retryable=no_responders,
                ) from exc

            if resp.head.status >= 400:
                if resp.head.status not in _KNOWN_ERROR_STATUSES:
                    raise UnknownReplyError(resp.head.status, resp.kind, resp.data)
                too_large = payload_too_large_from_state_reply(
                    envelope.kind, resp.head.status, resp.data
                )
                if too_large is not None:
                    raise too_large
                cancellation_error = cancellation_error_from_reply(
                    resp.head.status,
                    resp.kind,
                    resp.data,
                    envelope.data,
                )
                if cancellation_error is not None:
                    raise cancellation_error
                raise ServerError(resp.head.status, resp.kind, resp.data)

            return resp
        finally:
            await sub.unsubscribe()

    async def subscribe(self, subject: str, queue_group: str | None = None):
        """Subscribe to `subject` and yield raw NATS messages.

        Returns the nats-py subscription object. Callers iterate with
        `async for msg in sub.messages:`.
        """
        if queue_group:
            return await self._nc.subscribe(subject, queue=queue_group)
        return await self._nc.subscribe(subject)

    async def close(self) -> None:
        try:
            await self._nc.drain()
        finally:
            self._connection._listeners.clear()


class UnknownReplyError(ServerError):
    """A reply this SDK revision does not recognize.

    The status or Connect error code is outside the engine contract this SDK
    knows. The mutation outcome is ambiguous, so the caller must reconcile
    durable state instead of retrying an irreversible effect.
    """

    def __init__(
        self,
        status: int,
        kind: str,
        data: Any,
        *,
        code: str | None = None,
    ) -> None:
        super().__init__(status, kind, data)
        self.code = code

    @property
    def is_infrastructure(self) -> bool:
        return False


class MalformedReplyError(ConnectionError):
    """A reply arrived truncated or could not be parsed.

    ``retryable`` is false when the SDK cannot tell what the reply means.
    A NATS no-responders status reply keeps it true: the request did not
    reach the engine, so repeating the same request identity is safe.
    """

    def __init__(self, message: str, *, retryable: bool = True) -> None:
        super().__init__(message)
        self.retryable = retryable


def is_infrastructure_error(error: BaseException) -> bool:
    """Whether a request failed in transport or on a server fault.

    Every 4xx is an application error: the server understood the request
    and refused it.
    """
    if isinstance(error, ServerError):
        return error.is_infrastructure
    if isinstance(error, MalformedReplyError):
        return error.retryable
    return isinstance(
        error,
        (ConnectionError, TimeoutError, asyncio.TimeoutError, nats.errors.Error, httpx.TransportError),
    )


def is_ambiguous_reply(error: BaseException) -> bool:
    """Whether an error means the reply cannot safely drive another effect."""
    if isinstance(error, UnknownReplyError):
        return True
    return isinstance(error, MalformedReplyError) and not error.retryable


def is_fencing_conflict(error: BaseException) -> bool:
    """Whether a recognized task-mutation 409 ends this caller's ownership.

    The engine uses one 409 body for a stale task version, a task that is no
    longer acquired, and a root that is not live. All of them mean the caller
    must stop acting as the owner. An unknown reply is ambiguous and is not a
    known 409, even when its status is 409.
    """
    return (
        isinstance(error, ServerError)
        and not isinstance(error, UnknownReplyError)
        and error.status == 409
    )


def is_retry_policy_mismatch(error: BaseException) -> bool:
    """Whether a refused retry decision names a different retained policy.

    NATS returns the typed code in the response data. Connect collapses the
    same refusal to an ``already_exists`` error whose message carries the
    engine code.
    """
    if not isinstance(error, ServerError) or error.status != 409:
        return False
    if isinstance(error.data, dict):
        if error.data.get("code") == RETRY_POLICY_MISMATCH_CODE:
            return True
    return RETRY_POLICY_MISMATCH_CODE in str(error.data)


def is_version_mismatch(error: BaseException) -> bool:
    """Whether a claim was refused because the declaration does not match.

    The engine leaves the task state, lease version, attempt, and retry
    envelope untouched, so the worker must not treat this as a failure.
    """
    if (
        not isinstance(error, ServerError)
        or isinstance(error, UnknownReplyError)
        or error.status != 409
    ):
        return False
    if isinstance(error.data, dict):
        return (
            error.data.get("reason") == "version_mismatch"
            or error.data.get("code") == "version_mismatch"
        )
    return error.data == "version_mismatch" or (
        task_error_data_from_message(error.kind, error.status, error.data) is not None
    )


def retry_policy_mismatch_ids(
    error: BaseException,
) -> tuple[str | None, str | None]:
    """Extract retained and provided policy ids from a mismatch reply."""
    if not isinstance(error, ServerError) or not isinstance(error.data, dict):
        return None, None
    expected = error.data.get("expectedPolicyId")
    provided = error.data.get("providedPolicyId")
    return (
        expected if isinstance(expected, str) else None,
        provided if isinstance(provided, str) else None,
    )


async def discover_engine(network: Network) -> EngineInfo:
    """Read the capability contract of the engine instance that answers.

    A legacy engine that answers ``engine.info`` with an unknown-operation
    response is incompatible. Transport failures and server faults are
    unavailable so the caller can retry later.
    """
    envelope = Envelope(
        kind=ENGINE_INFO_KIND,
        head=Head(corrId=new_corr_id(), version=VERSION),
        data={},
    )
    try:
        response = await network.send(envelope)
    except ServerError as exc:
        if exc.status in (400, 404, 501):
            raise EngineIncompatibleError(
                f"engine does not support {ENGINE_INFO_KIND}: status={exc.status}"
            ) from exc
        if exc.status < 500 and exc.status not in (408, 429):
            raise
        raise EngineUnavailableError(
            f"engine discovery failed: status={exc.status}"
        ) from exc
    except MalformedReplyError as exc:
        raise EngineIncompatibleError("engine returned a malformed discovery reply") from exc
    except (
        ConnectionError,
        TimeoutError,
        asyncio.TimeoutError,
        nats.errors.Error,
        httpx.TransportError,
    ) as exc:
        raise EngineUnavailableError(f"engine discovery unavailable: {exc}") from exc

    try:
        return EngineInfo.model_validate(response.data)
    except (TypeError, ValueError) as exc:
        raise EngineIncompatibleError("engine returned invalid discovery data") from exc


class LazyNatsNetwork(Network):
    """NATS network that defers connection until first use.

    The underlying `NatsNetwork` is created on demand, guarded by an
    `asyncio.Lock`.  A failed attempt is not cached: the next operation
    retries the connection so transient failures do not permanently break
    the client.  The `nats_url` is included in the error message so callers
    can identify the bad address.
    """

    def __init__(self, nats_url: str, origin: str) -> None:
        self._nats_url = nats_url
        self._origin = origin
        self._inner: NatsNetwork | None = None
        self._lock: asyncio.Lock | None = None
        self._state = "connecting"
        self._listeners: list[Callable[[str], None]] = []

    def _get_lock(self) -> asyncio.Lock:
        if self._lock is None:
            self._lock = asyncio.Lock()
        return self._lock

    @property
    def delivery_state(self) -> str:
        if self._inner is not None:
            return self._inner.delivery_state
        return self._state

    def add_connection_listener(self, callback: Callable[[str], None]) -> None:
        self._listeners.append(callback)
        if self._inner is not None:
            self._inner.add_connection_listener(callback)

    def _remove_connection_listener(self, callback: Callable[[str], None]) -> None:
        try:
            self._listeners.remove(callback)
        except ValueError:
            pass
        if self._inner is not None:
            self._inner._remove_connection_listener(callback)

    def _set_state(self, state: str) -> None:
        if state == self._state:
            return
        self._state = state
        for callback in tuple(self._listeners):
            try:
                callback(state)
            except Exception:
                logger.debug("connection listener failed", exc_info=True)

    async def _ensure_connected(self) -> NatsNetwork:
        lock = self._get_lock()
        async with lock:
            if self._inner is None:
                try:
                    inner = await NatsNetwork.connect(self._nats_url, self._origin)
                except Exception as exc:
                    self._set_state("disconnected")
                    raise ConnectionError(
                        f"NATS connection failed ({self._nats_url}): {exc}"
                    ) from exc
                for callback in self._listeners:
                    inner.add_connection_listener(callback)
                self._inner = inner
                self._state = "connected"
            return self._inner

    async def send(self, envelope: "Envelope") -> ResponseEnvelope:
        inner = await self._ensure_connected()
        return await inner.send(envelope)

    async def subscribe(self, subject: str, queue_group: str | None = None):
        inner = await self._ensure_connected()
        return await inner.subscribe(subject, queue_group)

    async def close(self) -> None:
        lock = self._get_lock()
        async with lock:
            if self._inner is not None:
                try:
                    await self._inner.close()
                finally:
                    self._inner = None
            try:
                self._set_state("closed")
            finally:
                self._listeners.clear()
