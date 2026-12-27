"""Durable actor submission and registered pull workers."""

from __future__ import annotations

import asyncio
import base64
import inspect
import json
import math
from collections import deque
from collections.abc import Callable
from dataclasses import dataclass
from typing import Annotated, Any, Generic, Literal, Self, TypeVar

from pydantic import BaseModel, Field, ValidationError, field_validator, model_validator

from durable_nats_sdk.codec import Codec, JsonCodec
from durable_nats_sdk.network import (
    Network,
    ServerError,
    is_ambiguous_reply,
    network_now_ms,
)
from durable_nats_sdk.objects import (
    ObjectTurnLostError,
    _identifier,
    _invalid,
    _ObjectCodec,
    _synchronous_result,
    _while_owned,
)
from durable_nats_sdk.wire import Envelope, Head, Value

S = TypeVar("S")
_KIND = "object.invoke"
_Status = Literal["queued", "running", "suspended", "succeeded", "failed", "cancelled"]
_Identifier = Annotated[str, Field(pattern=r"^[^\x00]+$")]
_MISSING = object()


class ActorInvocationConflictError(ServerError):
    """The invocation ID was already accepted with different parameters."""

    code = "invocation_conflict"

    def __init__(self) -> None:
        super().__init__(409, _KIND, {"code": self.code})


class ActorTerminalError(Exception):
    """Raise inside a handler to fail the invocation without retrying."""


class ActorSuspended(Exception):
    """Internal control flow used after the engine durably releases a turn."""

    def __init__(self, wait_id: str):
        super().__init__(f"actor invocation suspended on {wait_id}")
        self.wait_id = wait_id


class _WaitingForChild(Exception):
    """The caller yielded its turn to a durable dependency."""


@dataclass(frozen=True)
class ActorWorkflowHandle:
    """Stable identity of a workflow started by an actor."""

    id: str


@dataclass(frozen=True)
class ActorAddress:
    """A retained invocation in the current origin."""

    name: str
    key: str
    invocation_id: str

    def __post_init__(self) -> None:
        _identifier(self.name, "name")
        _identifier(self.key, "key")
        _identifier(self.invocation_id, "invocation ID")


@dataclass(frozen=True)
class ActorInstruction:
    """One ordered instruction delivered to the current worker."""

    sequence: int
    instruction_id: str
    instruction: Any


@dataclass(frozen=True)
class ActorInvocation(ActorAddress):
    """A retained invocation snapshot. Only a succeeded invocation has a result."""

    method: str
    status: _Status
    sequence: int
    attempt: int
    max_attempts: int
    checkpoint_index: int
    input: Any
    progress: Any
    result: Any
    steering: Any = None
    wait_id: str | None = None
    resume_value: Any = None
    child: ActorAddress | None = None


class _Metadata(BaseModel):
    invocation_id: _Identifier = Field(alias="invocationId")
    method: _Identifier
    status: _Status
    sequence: int = Field(ge=1, le=2**32 - 1)
    attempt: int = Field(ge=0, le=100)
    max_attempts: int = Field(alias="maxAttempts", ge=1, le=100)
    checkpoint_index: int = Field(alias="checkpointIndex", ge=0, le=2**32 - 1)
    wait_id: _Identifier | None = Field(default=None, alias="waitId")
    child: ActorAddress | None = None

    @field_validator("child", mode="before")
    @classmethod
    def _child(cls, value: Any) -> ActorAddress:
        if not isinstance(value, dict) or value.keys() != {"name", "key", "invocationId"}:
            raise ValueError("invalid actor child")
        return ActorAddress(value["name"], value["key"], value["invocationId"])

    @model_validator(mode="after")
    def _validate_metadata(self) -> Self:
        if self.attempt > self.max_attempts or (self.status == "running" and not self.attempt):
            raise ValueError("invalid actor attempt")
        if (self.wait_id is not None) + (self.child is not None) != int(self.status == "suspended"):
            raise ValueError("invalid actor wait")
        return self


class ActorInspectionEntry(_Metadata, frozen=True, extra="forbid"):
    """Retained queue metadata without payloads, state or lease tokens."""

    pending_instructions: int = Field(alias="pendingInstructions", ge=0, le=100)
    lease_expirations: int = Field(alias="leaseExpirations", ge=0, le=2**32 - 1)


@dataclass(frozen=True)
class ActorInspection:
    """A page in submission order. Pass next_sequence as the next after_sequence."""

    name: str
    key: str
    entries: tuple[ActorInspectionEntry, ...]
    next_sequence: int | None


class _Page(BaseModel, extra="forbid"):
    status: Literal["inspected"]
    name: _Identifier
    key: _Identifier
    entries: list[ActorInspectionEntry] = Field(max_length=100)
    next_sequence: int | None = Field(default=None, alias="nextSequence", ge=1, le=2**32 - 1)


class _Instruction(BaseModel):
    sequence: int = Field(ge=1, le=2**32 - 1)
    instruction_id: _Identifier = Field(alias="instructionId")
    instruction: Value


class _Record(_Metadata):
    name: _Identifier
    key: _Identifier
    input: Value
    progress: Value | None = None
    result: Value | None = None
    steering: Value | None = None
    instructions: list[_Instruction] | None = Field(default=None, max_length=100)
    resume_value: Value | None = Field(default=None, alias="resumeValue")
    state: Value | None = None
    turn_token: _Identifier | None = Field(default=None, alias="turnToken")


class _ActorTransport(_ObjectCodec):
    def __init__(self, network: Network, name: str, codec: Codec | None) -> None:
        _identifier(name, "name")
        super().__init__(codec)
        if type(self._codec) is JsonCodec and self._codec._encryptor is not None:
            raise ValueError("durable actors do not support encrypted inputs")
        self.network = network
        self.name = name

    def snapshot(self, record: _Record) -> ActorInvocation:
        return ActorInvocation(
            name=record.name,
            key=record.key,
            invocation_id=record.invocation_id,
            method=record.method,
            status=record.status,
            sequence=record.sequence,
            attempt=record.attempt,
            max_attempts=record.max_attempts,
            checkpoint_index=record.checkpoint_index,
            input=self._decode(record.input, _KIND),
            progress=self._decode(record.progress, _KIND) if record.progress else None,
            result=self._decode(record.result, _KIND) if record.result else None,
            steering=self._decode(record.steering, _KIND) if record.steering else None,
            wait_id=record.wait_id,
            child=record.child,
            resume_value=self._decode(record.resume_value, _KIND) if record.resume_value else None,
        )

    def stable_payload(self, value: Any) -> Value:
        encoded = self._encode(value)
        if type(self._codec) is not JsonCodec:
            return encoded
        # Idempotency compares the encoded bytes, including map key order.
        raw = json.dumps(value, ensure_ascii=False, separators=(",", ":"), sort_keys=True)
        return Value(data=base64.urlsafe_b64encode(raw.encode()).rstrip(b"=").decode())

    async def steer(
        self, instruction: Any, instruction_id: str | None, **owner: Any
    ) -> _Record:
        if instruction_id is None:
            return await self.mutate(
                "steer", **owner, instruction=self._encode(instruction).model_dump_wire()
            )
        _identifier(instruction_id, "instruction ID")
        return await self.mutate(
            "enqueueinstruction", **owner, instructionId=instruction_id,
            instruction=self.stable_payload(instruction).model_dump_wire(),
        )

    async def send(self, action: str, **fields: Any) -> dict[str, Any]:
        data = {"name": self.name, "action": action, **fields}
        try:
            reply = await self.network.send(
                Envelope(kind=_KIND, head=Head(corrId=""), data=data)
            )
        except ServerError as exc:
            if exc.status == 409 and not is_ambiguous_reply(exc):
                code = exc.data.get("code") if isinstance(exc.data, dict) else exc.data
                if isinstance(code, str):
                    code = code.removeprefix(f"{_KIND}: ").partition(":")[0]
                if code == "invocation_conflict":
                    raise ActorInvocationConflictError() from exc
                if code == "turn_lost":
                    raise ObjectTurnLostError() from exc
            raise
        if reply.kind != _KIND or reply.head.status != 200 or not isinstance(reply.data, dict):
            raise _invalid(_KIND)
        return reply.data

    async def request(self, action: str, **fields: Any) -> _Record | None:
        data = await self.send(action, **fields)
        if action == "claim" and data == {"status": "idle"}:
            return None
        try:
            record = _Record.model_validate(data, strict=True)
        except ValidationError as exc:
            raise _invalid(_KIND) from exc
        if (
            record.name != self.name
            or record.key != fields.get("key", record.key)
            or record.method != fields.get("method", record.method)
            or record.invocation_id != fields.get("invocationId", record.invocation_id)
            or record.max_attempts != fields.get("maxAttempts", record.max_attempts)
            or (record.status == "succeeded") != (record.result is not None)
            or (record.checkpoint_index > 0) != (record.progress is not None)
            or (record.turn_token is not None) != (action == "claim")
            or (record.state is not None and action != "claim")
            or (
                action in ("claim", "checkpoint", "renew", "readsteering")
                and record.status != "running"
            )
            or (action == "readsteering" and record.instructions is None)
            or (
                action == "complete" and record.status != "succeeded"
                and not (record.status == "queued" and "ackSteeringThrough" in fields)
            )
            or (
                action == "waitchild" and record.status != "queued"
                and record.child != ActorAddress(
                    fields["targetName"], fields["targetKey"], fields["childInvocationId"]
                )
            )
            or (action == "fail" and record.status not in ("queued", "failed"))
            or (action == "cancel" and record.status in ("queued", "running"))
            or (
                action == "checkpoint"
                and record.checkpoint_index != fields["checkpointIndex"] + 1
            )
            or (
                action == "complete"
                and record.checkpoint_index != fields["checkpointIndex"]
            )
        ):
            raise _invalid(_KIND)
        return record

    async def mutate(self, action: str, **fields: Any) -> _Record:
        record = await self.request(action, **fields)
        if record is None:
            raise _invalid(_KIND)
        return record


class ActorClient:
    """Submit and inspect work by key without loading application handlers."""

    def __init__(
        self, network: Network, name: str, *, codec: Codec | None = None,
        workflow_target: str | None = None,
    ) -> None:
        self._transport = _ActorTransport(network, name, codec)
        self._workflow_target = workflow_target

    async def start_workflow(
        self,
        workflow_id: str,
        function_name: str,
        args: list[Any] | None = None,
        *,
        version: str | None = None,
    ) -> ActorWorkflowHandle:
        """Start a workflow with a stable ID and return its durable identity."""
        _identifier(workflow_id, "workflow ID")
        _identifier(function_name, "function name")
        if version is not None:
            _identifier(version, "version")
        if self._workflow_target is None:
            raise TypeError("workflow_target is required for actor-to-workflow calls")
        function = function_name if version is None else f"{function_name}@{version}"
        param = self._transport._encode({"func": function, "args": args or [], "kwargs": {}})
        envelope = Envelope(
            kind="promise.create",
            head=Head(corrId=""),
            data={
                "id": workflow_id,
                "timeoutAt": network_now_ms(self._transport.network) + 24 * 60 * 60 * 1000,
                "param": param.model_dump_wire(),
                "tags": {"workflow:fn": function_name, "workflow:target": self._workflow_target},
            },
        )
        await self._transport.network.send(envelope)
        return ActorWorkflowHandle(workflow_id)

    async def call_workflow(
        self, workflow_id: str, function_name: str, args: list[Any] | None = None, *, version: str | None = None
    ) -> ActorWorkflowHandle:
        return await self.start_workflow(workflow_id, function_name, args, version=version)

    async def submit(
        self,
        key: str,
        method: str,
        value: Any,
        *,
        invocation_id: str,
        max_attempts: int = 3,
    ) -> ActorInvocation:
        """Return after durable acceptance. A matching retry returns the current record."""
        _identifier(key, "key")
        _identifier(method, "method")
        _identifier(invocation_id, "invocation ID")
        if type(max_attempts) is not int or not 1 <= max_attempts <= 100:
            raise ValueError("max_attempts must be an integer from 1 to 100")
        encoded = self._transport.stable_payload(value)
        record = await self._transport.mutate(
            "submit",
            key=key,
            method=method,
            invocationId=invocation_id,
            input=encoded.model_dump_wire(),
            maxAttempts=max_attempts,
        )
        return self._transport.snapshot(record)

    async def get(self, key: str, invocation_id: str) -> ActorInvocation:
        """Read the retained status, checkpoint and result from any client."""
        return await self._read("get", key, invocation_id)

    async def inspect(
        self, key: str, *, after_sequence: int = 0, limit: int = 50
    ) -> ActorInspection:
        """Read retained FIFO metadata for this key, excluding application payloads."""
        _identifier(key, "key")
        if type(after_sequence) is not int or not 0 <= after_sequence < 2**32:
            raise ValueError("after_sequence must be an unsigned 32-bit integer")
        if type(limit) is not int or not 1 <= limit <= 100:
            raise ValueError("limit must be an integer from 1 to 100")
        data = await self._transport.send(
            "inspect", key=key, afterSequence=after_sequence, limit=limit
        )
        try:
            page = _Page.model_validate(data, strict=True)
        except ValidationError as exc:
            raise _invalid(_KIND) from exc
        if page.name != self._transport.name or page.key != key or len(page.entries) > limit:
            raise _invalid(_KIND)
        previous = after_sequence
        for entry in page.entries:
            if entry.sequence <= previous:
                raise _invalid(_KIND)
            previous = entry.sequence
        if page.next_sequence is not None and (not page.entries or page.next_sequence != previous):
            raise _invalid(_KIND)
        return ActorInspection(page.name, key, tuple(page.entries), page.next_sequence)

    async def cancel(self, key: str, invocation_id: str) -> ActorInvocation:
        """Retire queued or running work, preserving already committed checkpoints."""
        return await self._read("cancel", key, invocation_id)

    async def suspend(self, key: str, invocation_id: str, wait_id: str) -> ActorInvocation:
        """Release the attempt while retaining its logical place and checkpoint."""
        _identifier(wait_id, "wait ID")
        return await self._transport_snapshot("suspend", key, invocation_id, waitId=wait_id)

    async def resume(
        self, key: str, invocation_id: str, *, wait_id: str, value: Any = _MISSING
    ) -> ActorInvocation:
        """Resume only the named wait, optionally recording a wake value."""
        _identifier(wait_id, "wait ID")
        fields: dict[str, Any] = {"waitId": wait_id}
        if value is not _MISSING:
            fields["value"] = self._transport._encode(value).model_dump_wire()
        return await self._transport_snapshot("resume", key, invocation_id, **fields)

    async def steer(
        self, key: str, invocation_id: str, instruction: Any, *, instruction_id: str | None = None
    ) -> ActorInvocation:
        """Supply an ID for durable ordered steering. Omit it for the next-claim slot."""
        _identifier(key, "key")
        _identifier(invocation_id, "invocation ID")
        record = await self._transport.steer(
            instruction, instruction_id, key=key, invocationId=invocation_id
        )
        return self._transport.snapshot(record)

    async def send(
        self, key: str, invocation_id: str, *, message_id: str,
        target_name: str, target_key: str, payload: Any,
    ) -> ActorInvocation:
        """Persist an outgoing message intent with the actor invocation."""
        for value, field in ((message_id, "message ID"), (target_name, "target name"), (target_key, "target key")):
            _identifier(value, field)
        encoded = self._transport._encode(payload)
        return await self._transport_snapshot(
            "send", key, invocation_id, messageId=message_id,
            targetName=target_name, targetKey=target_key, payload=encoded.model_dump_wire(),
        )

    async def _transport_snapshot(self, action: str, key: str, invocation_id: str, **fields: Any) -> ActorInvocation:
        _identifier(key, "key")
        _identifier(invocation_id, "invocation ID")
        record = await self._transport.mutate(action, key=key, invocationId=invocation_id, **fields)
        return self._transport.snapshot(record)

    async def _read(self, action: str, key: str, invocation_id: str) -> ActorInvocation:
        _identifier(key, "key")
        _identifier(invocation_id, "invocation ID")
        record = await self._transport.mutate(
            action, key=key, invocationId=invocation_id
        )
        return self._transport.snapshot(record)


class ActorContext(Generic[S]):
    """Mutable state for one attempt, initialized from the last committed version."""

    def __init__(
        self, transport: _ActorTransport, claim: _Record, state: S,
        workflow_target: str | None = None,
    ) -> None:
        self.key = claim.key
        self.invocation_id = claim.invocation_id
        self.attempt = claim.attempt
        self.state = state
        self.progress = (
            transport._decode(claim.progress, _KIND) if claim.progress else None
        )
        self._index = claim.checkpoint_index
        self._transport = transport
        self._workflow_target = workflow_target
        self._owner = {
            "key": claim.key, "invocationId": claim.invocation_id, "turnToken": claim.turn_token
        }
        self._active = True
        self._checkpointing = False
        self._steering = claim.steering
        self._read_through: int | None = None
        self._resume_value = claim.resume_value

    def _close(self) -> None:
        self._active = False

    def _check_available(self) -> None:
        if not self._active:
            raise ObjectTurnLostError()
        if self._checkpointing:
            raise RuntimeError("await each checkpoint, steering read or child wait before starting the next")

    def _acknowledgement(self) -> dict[str, int]:
        if self._read_through is None:
            return {}
        return {"ackSteeringThrough": self._read_through}

    @property
    def checkpoint_index(self) -> int:
        return self._index

    @property
    def steering(self) -> Any:
        return self._transport._decode(self._steering, _KIND) if self._steering else None

    @property
    def resume_value(self) -> Any:
        return self._transport._decode(self._resume_value, _KIND) if self._resume_value else None

    async def suspend(self, wait_id: str) -> None:
        _identifier(wait_id, "wait ID")
        self._check_available()
        await self._transport.mutate("suspend", **self._owner, waitId=wait_id)
        self._active = False
        raise ActorSuspended(wait_id)

    async def steer(self, instruction: Any, *, instruction_id: str | None = None) -> None:
        """Queue an instruction under this lease, or replace the legacy slot without an ID."""
        if not self._active:
            raise ObjectTurnLostError()
        record = await self._transport.steer(instruction, instruction_id, **self._owner)
        if instruction_id is None:
            self._steering = record.steering

    async def read_steering(self) -> tuple[ActorInstruction, ...]:
        """Read fresh instructions. A checkpoint or completion confirms the read prefix."""
        self._check_available()
        self._checkpointing = True
        try:
            record = await self._transport.mutate("readsteering", **self._owner)
            if not self._active:
                raise ObjectTurnLostError()
            batch = record.instructions
            if batch is None or any(a.sequence + 1 != b.sequence for a, b in zip(batch, batch[1:])):
                raise _invalid(_KIND)
            through = self._read_through or 0
            fresh = tuple(
                ActorInstruction(item.sequence, item.instruction_id, self._transport._decode(item.instruction, _KIND))
                for item in batch if item.sequence > through
            )
            self._read_through = fresh[-1].sequence if fresh else through
            return fresh
        finally:
            self._checkpointing = False

    async def send(
        self, *, message_id: str, target_name: str, target_key: str, payload: Any
    ) -> None:
        for value, field in ((message_id, "message ID"), (target_name, "target name"), (target_key, "target key")):
            _identifier(value, field)
        if not self._active:
            raise ObjectTurnLostError()
        encoded = self._transport._encode(payload)
        await self._transport.mutate(
            "send", **self._owner, messageId=message_id, targetName=target_name,
            targetKey=target_key, payload=encoded.model_dump_wire(),
        )

    async def call_actor(
        self, *, target_name: str, target_key: str, method: str,
        input: Any, child_invocation_id: str,
    ) -> ActorInvocation:
        if not self._active:
            raise ObjectTurnLostError()
        client = ActorClient(self._transport.network, target_name, codec=self._transport._codec)
        return await client.submit(target_key, method, input, invocation_id=child_invocation_id)

    async def wait_for_child(self, child: ActorAddress) -> ActorInvocation:
        """Return a terminal child or suspend. Re-enter with the same child ID after wake."""
        self._check_available()
        if not isinstance(child, ActorAddress):
            raise TypeError("child must be an ActorAddress or ActorInvocation")
        self._checkpointing = True
        try:
            client = ActorClient(self._transport.network, child.name, codec=self._transport._codec)
            current = await client.get(child.key, child.invocation_id)
            if not self._active:
                raise ObjectTurnLostError()
            if current.status in ("succeeded", "failed", "cancelled"):
                return current
            try:
                await self._transport.mutate(
                    "waitchild", **self._owner, targetName=child.name,
                    targetKey=child.key, childInvocationId=child.invocation_id,
                )
            except BaseException as exc:
                # A lost registration reply can mean the lease has already been released.
                if (
                    not isinstance(exc, ServerError)
                    or exc.is_infrastructure
                    or is_ambiguous_reply(exc)
                ):
                    self._close()
                raise
            self._close()
            raise _WaitingForChild()
        finally:
            self._checkpointing = False

    async def call_workflow(
        self, workflow_id: str, function_name: str, args: list[Any] | None = None, *, version: str | None = None
    ) -> ActorWorkflowHandle:
        if not self._active:
            raise ObjectTurnLostError()
        client = ActorClient(
            self._transport.network, self._transport.name,
            codec=self._transport._codec, workflow_target=self._workflow_target,
        )
        return await client.start_workflow(workflow_id, function_name, args, version=version)

    async def checkpoint(
        self, progress: Any, *, messages: list[dict[str, Any]] | None = None
    ) -> None:
        """Commit the current state and progress atomically while keeping this turn."""
        self._check_available()
        state = self._transport._encode(self.state)
        marker = self._transport._encode(progress)
        self._checkpointing = True
        try:
            encoded_messages = None
            if messages is not None:
                encoded_messages = []
                for message in messages:
                    for field in ("messageId", "targetName", "targetKey"):
                        _identifier(message[field], field)
                    encoded_messages.append({
                        "messageId": message["messageId"],
                        "targetName": message["targetName"],
                        "targetKey": message["targetKey"],
                        "payload": self._transport._encode(message["payload"]).model_dump_wire(),
                    })
            record = await self._transport.mutate(
                "checkpoint",
                **self._owner,
                **self._acknowledgement(),
                checkpointIndex=self._index,
                state=state.model_dump_wire(),
                progress=marker.model_dump_wire(),
                **({"messages": encoded_messages} if encoded_messages is not None else {}),
            )
            self._index = record.checkpoint_index
            if self._read_through is not None:
                self._read_through = 0
            self.progress = self._transport._decode(record.progress, _KIND)
        except BaseException:
            # A lost reply makes the checkpoint index uncertain. Fence this attempt locally.
            self._active = False
            raise
        finally:
            self._checkpointing = False


class ActorWorker(Generic[S]):
    """Claim the oldest eligible invocation for a registered method."""

    def __init__(
        self,
        network: Network,
        name: str,
        initial_state: S,
        *,
        lease_ms: int = 30_000,
        codec: Codec | None = None,
        workflow_target: str | None = None,
    ) -> None:
        if type(lease_ms) is not int or not 1000 <= lease_ms <= 300_000:
            raise ValueError("lease_ms must be an integer from 1000 to 300000")
        self._transport = _ActorTransport(network, name, codec)
        self._initial = self._transport._encode(initial_state)
        self._lease_ms = lease_ms
        self._workflow_target = workflow_target
        self._handlers: dict[str, Callable[[ActorContext[S], Any], Any]] = {}
        self._methods: deque[str] = deque()

    def register(
        self, method: str, handler: Callable[[ActorContext[S], Any], Any]
    ) -> None:
        """Serve one method. A handler accepts (context, input) and may be async."""
        _identifier(method, "method")
        if (
            not callable(handler)
            or inspect.isasyncgenfunction(handler)
            or inspect.isgeneratorfunction(handler)
        ):
            raise TypeError("actor handler must be a synchronous or async function")
        if method in self._handlers:
            raise ValueError("duplicate actor method")
        self._handlers[method] = handler
        self._methods.append(method)

    async def run_once(self) -> ActorInvocation | None:
        """Try each registered method once and run at most one attempt."""
        if not self._methods:
            raise ValueError("register an actor handler before starting the worker")
        for _ in range(len(self._methods)):
            method = self._methods[0]
            self._methods.rotate(-1)
            started = asyncio.get_running_loop().time()
            claim = await self._transport.request(
                "claim", method=method, leaseMs=self._lease_ms
            )
            if claim is not None:
                return await self._execute(claim, started)
        return None

    async def run(self, *, poll_interval: float = 0.05) -> None:
        """Pull work until cancelled. Run multiple workers for parallel keys."""
        if not math.isfinite(poll_interval) or poll_interval <= 0:
            raise ValueError("poll_interval must be positive and finite")
        while True:
            try:
                if await self.run_once() is None:
                    await asyncio.sleep(poll_interval)
            except ObjectTurnLostError:
                continue

    async def _execute(self, claim: _Record, started: float) -> ActorInvocation:
        transport = self._transport
        ttl = self._lease_ms / 1000
        initial = (
            claim.state
            if claim.state is not None
            else self._initial.model_copy(deep=True)
        )
        ctx = ActorContext(
            transport, claim, transport._decode(initial, _KIND), self._workflow_target
        )
        argument = transport._decode(claim.input, _KIND)

        async def invoke() -> Any:
            if asyncio.get_running_loop().time() >= started + ttl:
                raise ObjectTurnLostError()
            result = self._handlers[claim.method](ctx, argument)
            if inspect.isawaitable(result):
                result = await result
            return _synchronous_result(result)

        async def renew() -> bool:
            if not ctx._active:
                return False
            await transport.mutate("renew", **ctx._owner, leaseMs=self._lease_ms)
            return True

        try:
            result = await _while_owned(invoke(), renew, started, ttl, ctx._close)
            if not ctx._active or ctx._checkpointing:
                raise ObjectTurnLostError()
            state = transport._encode(ctx.state)
            output = transport._encode(result)
        except (ActorSuspended, _WaitingForChild):
            record = await transport.mutate(
                "get", key=claim.key, invocationId=claim.invocation_id
            )
            return transport.snapshot(record)
        except ObjectTurnLostError:
            raise
        except Exception as exc:
            if not ctx._active or ctx._checkpointing:
                raise
            action = "fail"
            fields: dict[str, Any] = {
                "retryable": not isinstance(exc, ActorTerminalError)
            }
        else:
            action = "complete"
            fields = {
                **ctx._acknowledgement(),
                "checkpointIndex": ctx.checkpoint_index,
                "state": state.model_dump_wire(),
                "result": output.model_dump_wire(),
            }
        finally:
            ctx._close()
        # An ambiguous outcome is resolved by reading the retained invocation.
        # Sending a second mutation here could discard a successful completion.
        record = await transport.mutate(action, **ctx._owner, **fields)
        return transport.snapshot(record)
