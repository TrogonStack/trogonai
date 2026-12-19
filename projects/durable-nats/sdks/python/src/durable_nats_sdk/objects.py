"""Keyed application state with optimistic updates and exclusive actor turns."""

from __future__ import annotations

import asyncio
import copy
import hashlib
import inspect
import logging
import math
import re
from collections.abc import Awaitable, Callable, Coroutine, Mapping
from dataclasses import dataclass, field
from typing import Any, Generic, TypeVar
from uuid import uuid4

from pydantic import BaseModel, Field, StrictBool, StrictInt, ValidationError

from durable_nats_sdk.codec import Codec, JsonCodec
from durable_nats_sdk.network import MalformedReplyError, Network, ServerError
from durable_nats_sdk.protection import canonical_encode
from durable_nats_sdk.wire import Envelope, Head, Value

S = TypeVar("S")
_MISSING = object()
_MAX_VERSION = 2**53 - 1
_MAX_ATTEMPTS = 8
_LOG = logging.getLogger(__name__)


class ObjectCommandConflictError(ServerError):
    """The command ID belongs to a different method or input."""

    code = "command_conflict"

    def __init__(self, kind: str = "object.commit") -> None:
        super().__init__(409, kind, {"code": self.code})


class ObjectContentionError(RuntimeError):
    """Another writer advanced the object during every commit attempt."""


class ObjectTurnBusyError(ServerError):
    """An optimistic write encountered an active or queued exclusive turn."""

    code = "turn_busy"

    def __init__(self) -> None:
        super().__init__(409, "object.commit", {"code": self.code})


class ObjectTurnLostError(RuntimeError):
    """The exclusive caller lost its queue position or ownership of the turn."""

    code = "turn_lost"

    def __init__(self) -> None:
        super().__init__("exclusive object turn lost")


@dataclass
class ObjectContext(Generic[S]):
    key: str
    state: S


@dataclass(frozen=True)
class ObjectViewContext(Generic[S]):
    """A detached snapshot. No view can commit state."""

    key: str
    state: S


def _identifier(value: str, field_name: str) -> None:
    if not isinstance(value, str) or not value or "\0" in value:
        raise ValueError(f"object {field_name} must be nonempty and contain no NUL")


@dataclass(frozen=True)
class DurableObject(Generic[S]):
    """Register synchronous handlers, views and optional async exclusive handlers."""

    name: str
    initial_state: S
    handlers: Mapping[
        str, Callable[[ObjectContext[S]], Any] | Callable[[ObjectContext[S], Any], Any]
    ] = field(default_factory=dict)
    views: Mapping[
        str,
        Callable[[ObjectViewContext[S]], Any]
        | Callable[[ObjectViewContext[S], Any], Any],
    ] = field(default_factory=dict)
    exclusive_handlers: Mapping[
        str, Callable[[ObjectContext[S]], Any] | Callable[[ObjectContext[S], Any], Any]
    ] = field(default_factory=dict)

    def __post_init__(self) -> None:
        _identifier(self.name, "name")
        if self.handlers.keys() & self.exclusive_handlers.keys():
            raise ValueError("duplicate object handler name")
        for methods, allow_async in (
            (self.handlers, False),
            (self.views, False),
            (self.exclusive_handlers, True),
        ):
            for name, method in methods.items():
                _identifier(name, "method")
                if (
                    not callable(method)
                    or (not allow_async and inspect.iscoroutinefunction(method))
                    or inspect.isasyncgenfunction(method)
                    or inspect.isgeneratorfunction(method)
                ):
                    raise TypeError(
                        "object methods must be synchronous functions or exclusive coroutines"
                    )


class _Receipt(BaseModel):
    version: StrictInt = Field(ge=1, le=_MAX_VERSION)
    fingerprint: str = Field(pattern="^[0-9a-f]{64}$")
    result: Value | None = None


class _Snapshot(BaseModel):
    version: StrictInt = Field(ge=0, le=_MAX_VERSION)
    state: Value | None = None
    receipt: _Receipt | None = None


class _Commit(BaseModel):
    version: StrictInt = Field(ge=0, le=_MAX_VERSION)
    committed: StrictBool
    duplicate: StrictBool
    receipt: _Receipt | None = None


class _TurnReply(BaseModel):
    granted: StrictBool
    position: StrictInt | None = Field(default=None, ge=1, le=2**32 - 1)
    turn_token: str | None = Field(
        default=None, alias="turnToken", pattern=r"^[^\x00]+$"
    )


@dataclass(frozen=True)
class _Command:
    identity: dict[str, str]
    argument: Any
    fingerprint: str | None


def _fingerprint(name: str, key: str, method: str, value: Any = _MISSING) -> str:
    command = [name, key, method]
    if value is not _MISSING:
        command.append(value)
    return hashlib.sha256(canonical_encode(command)).hexdigest()


def _invoke(fn: Callable[..., Any], context: Any, value: Any) -> Any:
    result = fn(context) if value is _MISSING else fn(context, copy.deepcopy(value))
    return _synchronous_result(result)


def _synchronous_result(result: Any) -> Any:
    if (
        inspect.isawaitable(result)
        or inspect.isgenerator(result)
        or inspect.isasyncgen(result)
    ):
        if inspect.iscoroutine(result) or inspect.isgenerator(result):
            result.close()
        raise TypeError("object methods must return a synchronous result")
    return result


def _invalid(kind: str) -> MalformedReplyError:
    return MalformedReplyError(f"invalid {kind} reply", retryable=False)


async def _while_owned(
    handler_call: Coroutine[Any, Any, Any],
    renew: Callable[[], Awaitable[bool]],
    started: float,
    ttl: float,
    on_interrupt: Callable[[], None] | None = None,
) -> Any:
    loop = asyncio.get_running_loop()
    # The caller owns renewal. Cancellation cannot leave a renewing task behind.
    handler = asyncio.create_task(handler_call)
    try:
        while True:
            done, _ = await asyncio.wait(
                {handler}, timeout=max(0, started + ttl / 3 - loop.time())
            )
            if done:
                return handler.result()
            expiry = started + ttl
            started = loop.time()
            if started >= expiry:
                raise ObjectTurnLostError()
            try:
                async with asyncio.timeout_at(expiry):
                    granted = await renew()
            except Exception as exc:
                raise ObjectTurnLostError() from exc
            if not granted:
                raise ObjectTurnLostError()
    finally:
        if on_interrupt and not handler.done():
            on_interrupt()
        handler.cancel()
        await asyncio.gather(handler, return_exceptions=True)


class _ObjectCodec:
    def __init__(self, codec: Codec | None) -> None:
        self._codec = codec if codec is not None else JsonCodec()
        if self._codec.protected:
            raise ValueError("durable objects do not support payload protection")

    def _encode(self, value: Any) -> Value:
        if type(self._codec) is JsonCodec:
            canonical_encode(value)
        encoded = self._codec.encode(value)
        if type(self._codec) is JsonCodec and self._codec.decode(encoded) != value:
            raise ValueError("object values must round-trip through JSON")
        return encoded

    def _decode(self, payload: Value, kind: str) -> Any:
        if type(self._codec) is not JsonCodec:
            return self._codec.decode(payload)
        if not payload.data or not re.fullmatch(r"[A-Za-z0-9_-]+", payload.data):
            raise _invalid(kind)
        try:
            value = self._codec.decode(payload)
            canonical_encode(value)
        except (TypeError, ValueError) as exc:
            raise _invalid(kind) from exc
        return value


class ObjectHandle(_ObjectCodec, Generic[S]):
    """A named object bound to a network origin and one key."""

    def __init__(
        self,
        network: Network,
        definition: DurableObject[S],
        key: str,
        codec: Codec | None = None,
    ) -> None:
        _identifier(key, "key")
        self.key = key
        self._definition = definition
        self._network = network
        super().__init__(codec)
        self._initial = self._encode(definition.initial_state)

    async def _send(self, kind: str, data: dict[str, Any]) -> dict[str, Any]:
        try:
            response = await self._network.send(
                Envelope(kind=kind, head=Head(corrId=""), data=data)
            )
        except ServerError as exc:
            if exc.status == 409:
                code = exc.data.get("code") if isinstance(exc.data, dict) else exc.data
                if isinstance(code, str):
                    code = code.removeprefix(f"{kind}: ").partition(":")[0]
                if code == "command_conflict":
                    raise ObjectCommandConflictError(kind) from exc
                if code == "turn_lost" and kind == "object.turn.commit":
                    raise ObjectTurnLostError() from exc
                if code == "turn_busy" and kind == "object.commit":
                    raise ObjectTurnBusyError() from exc
            raise
        if (
            response.kind != kind
            or response.head.status != 200
            or not isinstance(response.data, dict)
        ):
            raise _invalid(kind)
        return response.data

    async def _get(self, identity: dict[str, Any]) -> _Snapshot:
        data = await self._send("object.get", identity)
        try:
            snapshot = _Snapshot.model_validate(data, strict=True)
        except ValidationError as exc:
            raise _invalid("object.get") from exc
        if (snapshot.version == 0) != (snapshot.state is None) or (
            snapshot.receipt is not None
            and (
                "commandId" not in identity
                or snapshot.receipt.version > snapshot.version
            )
        ):
            raise _invalid("object.get")
        return snapshot

    def _state(self, snapshot: _Snapshot) -> S:
        state = (
            snapshot.state
            if snapshot.state is not None
            else self._initial.model_copy(deep=True)
        )
        return self._decode(state, "object.get")

    def _recall(self, receipt: _Receipt, fingerprint: str | None, kind: str) -> Any:
        if receipt.fingerprint != fingerprint:
            raise ObjectCommandConflictError()
        return (
            self._decode(receipt.result, kind) if receipt.result is not None else None
        )

    async def view(self, method: str, value: Any = _MISSING) -> Any:
        """Read a fresh snapshot without creating a new key or version."""
        fn = self._definition.views[method]
        snapshot = await self._get({"name": self._definition.name, "key": self.key})
        return _invoke(fn, ObjectViewContext(self.key, self._state(snapshot)), value)

    def _command(self, method: str, value: Any, command_id: str | None) -> _Command:
        name = self._definition.name
        identity = {"name": name, "key": self.key}
        argument = value if value is _MISSING else copy.deepcopy(value)
        fingerprint = None
        if command_id is not None:
            _identifier(command_id, "command ID")
            identity["commandId"] = command_id
            fingerprint = _fingerprint(name, self.key, method, argument)
        return _Command(identity, argument, fingerprint)

    async def _commit(
        self,
        command: _Command,
        version: int,
        state: S,
        result: Any,
        token: str | None = None,
    ) -> _Commit:
        kind = "object.turn.commit" if token is not None else "object.commit"
        data = {
            **command.identity,
            "expectedVersion": version,
            "state": self._encode(state).model_dump_wire(),
        }
        if token is not None:
            data["turnToken"] = token
        if command.fingerprint is not None:
            data["fingerprint"] = command.fingerprint
            data["result"] = self._encode(result).model_dump_wire()
        raw = await self._send(kind, data)
        try:
            outcome = _Commit.model_validate(raw, strict=True)
        except ValidationError as exc:
            raise _invalid(kind) from exc
        if not outcome.committed:
            if (
                outcome.duplicate
                or outcome.receipt is not None
                or outcome.version <= version
            ):
                raise _invalid(kind)
        elif (
            (not outcome.duplicate and outcome.version != version + 1)
            or (outcome.duplicate and command.fingerprint is None)
            or ((outcome.receipt is None) != (command.fingerprint is None))
            or (
                outcome.receipt is not None
                and outcome.receipt.version != outcome.version
            )
        ):
            raise _invalid(kind)
        return outcome

    async def call(
        self, method: str, value: Any = _MISSING, *, command_id: str | None = None
    ) -> Any:
        """Commit a pure mutation. Only an explicit version race retries the handler."""
        fn = self._definition.handlers[method]
        command = self._command(method, value, command_id)
        for _ in range(_MAX_ATTEMPTS):
            snapshot = await self._get(command.identity)
            if snapshot.receipt is not None:
                return self._recall(snapshot.receipt, command.fingerprint, "object.get")
            context = ObjectContext(self.key, self._state(snapshot))
            result = _invoke(fn, context, command.argument)
            outcome = await self._commit(
                command, snapshot.version, context.state, result
            )
            if not outcome.committed:
                continue
            if outcome.receipt is not None:
                return self._recall(
                    outcome.receipt, command.fingerprint, "object.commit"
                )
            return result
        raise ObjectContentionError("object changed during every commit attempt")

    async def _turn(
        self,
        action: str,
        lease_ms: int | None = None,
        token: str | None = None,
        *,
        waiter_id: str | None = None,
    ) -> _TurnReply:
        data: dict[str, Any] = {
            "name": self._definition.name,
            "key": self.key,
            "action": action,
        }
        if lease_ms is not None:
            data["leaseMs"] = lease_ms
        if token is not None:
            data["turnToken"] = token
        if waiter_id is not None:
            data["waiterId"] = waiter_id
        raw = await self._send("object.turn", data)
        try:
            reply = _TurnReply.model_validate(raw, strict=True)
        except ValidationError as exc:
            raise _invalid("object.turn") from exc
        expects_token = reply.granted and action in ("enqueue", "poll", "renew")
        if (
            (reply.turn_token is not None) != expects_token
            or (action == "renew" and reply.granted and reply.turn_token != token)
            or (action == "enqueue" and not reply.granted and reply.position is None)
            or (
                reply.position is not None
                and (reply.granted or action not in ("enqueue", "poll"))
            )
        ):
            raise _invalid("object.turn")
        return reply

    async def _invoke_exclusive(
        self,
        fn: Callable[..., Any],
        context: ObjectContext[S],
        argument: Any,
        token: str,
        lease_ms: int,
        started: float,
    ) -> Any:
        loop = asyncio.get_running_loop()
        ttl = lease_ms / 1000

        async def invoke() -> Any:
            if loop.time() >= started + ttl:
                raise ObjectTurnLostError()
            result = fn(context) if argument is _MISSING else fn(context, argument)
            if inspect.isawaitable(result):
                result = await result
            return _synchronous_result(result)

        async def renew() -> bool:
            return (await self._turn("renew", lease_ms, token)).granted

        return await _while_owned(invoke(), renew, started, ttl)

    async def call_exclusive(
        self,
        method: str,
        value: Any = _MISSING,
        *,
        command_id: str | None = None,
        lease_ms: int = 30_000,
        wait_timeout: float = 60.0,
    ) -> Any:
        """Wait up to wait_timeout seconds in FIFO order for this object's key.

        The engine orders calls by enqueue time. Losing a place in the queue or
        losing a lease ends the call. Use a stable command ID for lost commit replies.
        """
        if type(lease_ms) is not int or not 1000 <= lease_ms <= 300_000:
            raise ValueError("lease_ms must be an integer between 1000 and 300000")
        if (
            type(wait_timeout) not in (int, float)
            or not math.isfinite(wait_timeout)
            or wait_timeout <= 0
        ):
            raise ValueError("wait_timeout must be a positive finite number")
        fn = self._definition.exclusive_handlers.get(method)
        if fn is None:
            fn = self._definition.handlers[method]
        command = self._command(method, value, command_id)
        loop = asyncio.get_running_loop()
        waiter_id = uuid4().hex
        token = None
        released = False
        try:
            async with asyncio.timeout(wait_timeout):
                action = "enqueue"
                while token is None:
                    started = loop.time()
                    grant = await self._turn(action, lease_ms, waiter_id=waiter_id)
                    token = grant.turn_token
                    if token is None:
                        if grant.position is None:
                            raise ObjectTurnLostError()
                        action = "poll"
                        await asyncio.sleep(0.05)

            snapshot = await self._get(command.identity)
            if snapshot.receipt is not None:
                return self._recall(snapshot.receipt, command.fingerprint, "object.get")
            context = ObjectContext(self.key, self._state(snapshot))
            result = await self._invoke_exclusive(
                fn, context, command.argument, token, lease_ms, started
            )
            outcome = await self._commit(
                command, snapshot.version, context.state, result, token
            )
            if not outcome.committed:
                raise ObjectTurnLostError()
            released = not outcome.duplicate
            if outcome.receipt is not None:
                return self._recall(
                    outcome.receipt, command.fingerprint, "object.turn.commit"
                )
            return result
        finally:
            if not released:
                try:
                    async with asyncio.timeout(1):
                        if token is None:
                            await self._turn("withdraw", waiter_id=waiter_id)
                        else:
                            await self._turn("release", token=token)
                except Exception:
                    _LOG.warning("Object turn cleanup failed. The entry will expire.")
