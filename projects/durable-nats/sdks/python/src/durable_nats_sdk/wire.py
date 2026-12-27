"""Pydantic models mirroring the durable-nats JSON-over-NATS wire protocol.

Field names mirror the Rust structs in protocol.rs and cmd/client.rs.
camelCase aliases are used for serialization to match the server byte-for-byte.

VERSION matches the constant in src/protocol.rs.
"""

from __future__ import annotations

import re
from typing import Annotated, Any, Literal

from pydantic import AfterValidator, BaseModel, ConfigDict, Field


VERSION = "2026-04-01"
PYTHON_SDK_VERSION = "0.1.0"

ENGINE_INFO_KIND = "engine.info"
ENGINE_INFO_CAPABILITY = "engine.info.v1"
ENGINE_INFO_SCOPE = "responding_instance"
OBJECT_STATE_CAPABILITY = "object.state.v1"
OBJECT_INVOKE_CAPABILITY = "object.invoke.v1"
OBJECT_COORDINATION_CAPABILITY = "object.coordination.v1"
OBJECT_TURN_CAPABILITY = "object.turn.v1"
OBJECT_TURN_FIFO_CAPABILITY = "object.turn.fifo.v1"
SIGNAL_INBOX_CAPABILITY = "signal.inbox.v1"
SETTLEMENT_SEQUENCE_CAPABILITY = "promise.settlement_sequence.v1"
RETRY_ACCOUNTING_CAPABILITY = "task.retry_accounting.v1"
TASK_VERSION_ADMISSION_CAPABILITY = "task.version_admission.v1"
TASK_VERSION_ROUTING_CAPABILITY = "task.version_routing.v1"
RETRY_POLICY_ID_MAX_BYTES = 256
RETRY_AFTER_MAX_MS = 31_536_000_000
MAX_WORKER_DECLARATION_PAIRS = 256
FUNCTION_VERSION_TAG = "workflow:fn-version"

_FUNCTION_VERSION_RE = re.compile(r"[A-Za-z0-9_-]{1,64}")

RetryFailureClass = Literal[
    "business",
    "infrastructure",
    "lease_loss",
    "cancellation",
    "timeout",
    "unknown_provider_outcome",
]
RETRY_FAILURE_CLASSES: tuple[str, ...] = (
    "business",
    "infrastructure",
    "lease_loss",
    "cancellation",
    "timeout",
    "unknown_provider_outcome",
)


def validate_retry_policy_id(value: str) -> str:
    """Validate the engine's retry policy identity contract."""
    if not value:
        raise ValueError("retry policy id must not be empty")
    if len(value.encode("utf-8")) > RETRY_POLICY_ID_MAX_BYTES:
        raise ValueError("retry policy id must be at most 256 bytes")
    if "\x00" in value:
        raise ValueError("retry policy id must not contain null bytes")
    return value


RetryPolicyId = Annotated[str, AfterValidator(validate_retry_policy_id)]


def validate_function_version(value: str) -> str:
    """Validate the engine's opaque deployment version token."""
    if _FUNCTION_VERSION_RE.fullmatch(value) is None:
        raise ValueError("function version must match [A-Za-z0-9_-]{1,64}")
    return value


def normalize_function_version(value: str | int | None) -> str | None:
    """Return an opaque version token, accepting legacy integer callers."""
    if value is None:
        return None
    if isinstance(value, bool):
        raise ValueError("function version must be a string token")
    if isinstance(value, int):
        value = str(value)
    if not isinstance(value, str):
        raise TypeError("function version must be a string token")
    return validate_function_version(value)


def split_function_reference(value: str) -> tuple[str, str | None]:
    """Split ``name@version`` call-site sugar into its two parts."""
    if "@" in value:
        name, _, version = value.partition("@")
        return name, version or None
    return value, None


FunctionVersion = Annotated[str, AfterValidator(validate_function_version)]


class Value(BaseModel):
    """Mirrors protocol.rs `Value`.

    Both `headers` and `data` are optional and omitted when None
    (skip_serializing_if = "Option::is_none").
    """

    model_config = ConfigDict(populate_by_name=True, serialize_by_alias=True)

    headers: dict[str, str] | None = Field(default=None)
    data: str | None = Field(default=None)

    def model_dump_wire(self) -> dict[str, Any]:
        return self.model_dump(by_alias=True, exclude_none=True)


Tags = dict[str, str]


class Head(BaseModel):
    """Request head: mirrors cmd/client.rs `Head`.

    `workflow:origin` is serialized with its colon-containing key name.
    `status` is omitted when 0 (is_zero_i32 in Rust).
    """

    model_config = ConfigDict(populate_by_name=True, serialize_by_alias=True)

    corr_id: str = Field(alias="corrId")
    version: str = Field(default=VERSION)
    origin: str = Field(default="", alias="workflow:origin")
    debug_time: int | None = Field(default=None, alias="workflow:debug_time")

    def model_dump_wire(self) -> dict[str, Any]:
        d = self.model_dump(by_alias=True)
        if not d.get("workflow:origin"):
            d.pop("workflow:origin", None)
        if d.get("workflow:debug_time") is None:
            d.pop("workflow:debug_time", None)
        return d


class ResponseHead(BaseModel):
    """Response head from the server."""

    model_config = ConfigDict(populate_by_name=True, serialize_by_alias=True)

    corr_id: str = Field(alias="corrId")
    status: int
    version: str


class Envelope(BaseModel):
    """Top-level request/response envelope.

    `data` is an arbitrary dict that gets serialized as the JSON payload.
    """

    model_config = ConfigDict(populate_by_name=True, serialize_by_alias=True)

    kind: str
    head: Head
    data: dict[str, Any]

    def to_bytes(self) -> bytes:
        """Serialize to bytes with camelCase keys and no None fields."""
        d: dict[str, Any] = {
            "kind": self.kind,
            "head": self.head.model_dump_wire(),
            "data": self.data,
        }
        import json

        return json.dumps(d, separators=(",", ":")).encode()


class ResponseEnvelope(BaseModel):
    """Top-level response envelope from the server.

    `data` is `Any` because the server returns a dict for success responses
    (e.g. `{"promise": {...}}`) but a plain string for error responses (e.g.
    `"bad request"`). Callers branch on `head.status` before reading `data`.
    """

    model_config = ConfigDict(populate_by_name=True, serialize_by_alias=True)

    kind: str
    head: ResponseHead
    data: Any


class EngineInfo(BaseModel):
    """Capabilities reported by the engine instance that answered."""

    model_config = ConfigDict(populate_by_name=True, serialize_by_alias=True, frozen=True)

    protocol_version: str = Field(alias="protocolVersion")
    engine_version: str = Field(alias="engineVersion")
    instance_id: str = Field(alias="instanceId")
    capabilities: frozenset[str] = Field(default_factory=frozenset)
    scope: str


class DurablePromise(BaseModel):
    """Mirrors protocol.rs `Promise`; named DurablePromise here to avoid asyncio/JS Promise ambiguity."""

    model_config = ConfigDict(populate_by_name=True, serialize_by_alias=True)

    id: str
    state: str
    param: Value
    value: Value
    tags: dict[str, str] = Field(default_factory=dict)
    timeout_at: int = Field(alias="timeoutAt")
    created_at: int = Field(alias="createdAt")
    settled_at: int | None = Field(default=None, alias="settledAt")
    settlement_seq: int | None = Field(
        default=None, alias="settlementSeq", ge=0, strict=True
    )

    @property
    def is_pending(self) -> bool:
        return self.state == "pending"

    @property
    def is_settled(self) -> bool:
        return self.state != "pending"

    @property
    def is_resolved(self) -> bool:
        return self.state == "resolved"

    @property
    def is_rejected(self) -> bool:
        return self.state.startswith("rejected")


class Task(BaseModel):
    """Mirrors protocol.rs `Task`."""

    model_config = ConfigDict(populate_by_name=True, serialize_by_alias=True)

    id: str
    state: str
    version: int
    resumes: list[str] = Field(default_factory=list)
    ttl: int | None = Field(default=None)
    pid: str | None = Field(default=None)
    attempt: int | None = Field(default=None, ge=0, strict=True)
    attempt_count: int | None = Field(
        default=None, alias="attemptCount", ge=0, strict=True
    )
    policy_id: RetryPolicyId | None = Field(default=None, alias="policyId")
    failure_class: RetryFailureClass | None = Field(
        default=None, alias="failureClass"
    )
    next_retry_at: int | None = Field(
        default=None, alias="nextRetryAt", strict=True
    )
    parked: TaskParking | None = Field(default=None)


class TaskParking(BaseModel):
    """Diagnostics for a versioned task awaiting a compatible worker."""

    model_config = ConfigDict(populate_by_name=True, serialize_by_alias=True)

    reason: Literal["version_unavailable"]
    function: str
    version: str
    subject: str
    dispatch_count: int = Field(alias="dispatchCount", ge=0, strict=True)
    last_dispatch_at: int = Field(alias="lastDispatchAt", strict=True)


class WorkerFunction(BaseModel):
    """One function and optional deployment version a worker serves."""

    model_config = ConfigDict(populate_by_name=True, serialize_by_alias=True)

    function: str = Field(min_length=1)
    version: FunctionVersion | None = Field(default=None)

    def model_dump_wire(self) -> dict[str, Any]:
        return self.model_dump(by_alias=True, exclude_none=True)


WorkerDeclaration = Annotated[
    list[WorkerFunction],
    Field(max_length=MAX_WORKER_DECLARATION_PAIRS),
]


# ---- Request data shapes ----

class PromiseGetData(BaseModel):
    model_config = ConfigDict(populate_by_name=True, serialize_by_alias=True)
    id: str


class PromiseCreateData(BaseModel):
    model_config = ConfigDict(populate_by_name=True, serialize_by_alias=True)
    id: str
    timeout_at: int = Field(alias="timeoutAt")
    param: Value = Field(default_factory=Value)
    tags: Tags = Field(default_factory=dict)

    def to_dict(self) -> dict[str, Any]:
        d: dict[str, Any] = {"id": self.id, "timeoutAt": self.timeout_at}
        param_d = self.param.model_dump_wire()
        if param_d:
            d["param"] = param_d
        else:
            d["param"] = {}
        if self.tags:
            d["tags"] = self.tags
        else:
            d["tags"] = {}
        return d


class PromiseSettleData(BaseModel):
    """Mirrors protocol.rs `PromiseSettleData`."""

    model_config = ConfigDict(populate_by_name=True, serialize_by_alias=True)
    id: str
    state: str
    value: Value = Field(default_factory=Value)

    def to_dict(self) -> dict[str, Any]:
        d: dict[str, Any] = {"id": self.id, "state": self.state}
        value_d = self.value.model_dump_wire()
        d["value"] = value_d if value_d else {}
        return d


class TaskAcquireData(BaseModel):
    model_config = ConfigDict(populate_by_name=True, serialize_by_alias=True)
    id: str
    version: int
    pid: str
    ttl: int
    declaration: WorkerDeclaration = Field(default_factory=list)

    def model_dump_wire(self) -> dict[str, Any]:
        data = self.model_dump(by_alias=True, exclude_none=True)
        if not data["declaration"]:
            data.pop("declaration")
        return data


class WorkerAnnounceData(BaseModel):
    """A wake signal carrying the functions a worker can serve."""

    model_config = ConfigDict(populate_by_name=True, serialize_by_alias=True)

    group: str = Field(min_length=1)
    declaration: WorkerDeclaration = Field(default_factory=list)

    def model_dump_wire(self) -> dict[str, Any]:
        data = self.model_dump(by_alias=True, exclude_none=True)
        if not data["declaration"]:
            data.pop("declaration")
        return data


class TaskFulfillData(BaseModel):
    """Mirrors protocol.rs `TaskFulfillData`, simplified (no nested raw action)."""

    model_config = ConfigDict(populate_by_name=True, serialize_by_alias=True)
    id: str
    version: int
    action: dict[str, Any]


class TaskRetryDecision(BaseModel):
    """One application retry charge committed with a task release.

    The engine owns the attempt count and computes the due time from its own
    clock, so the worker supplies only the relative delay.
    """

    model_config = ConfigDict(populate_by_name=True, serialize_by_alias=True)

    policy_id: RetryPolicyId = Field(alias="policyId")
    failure_class: RetryFailureClass = Field(alias="failureClass")
    retry_after: int = Field(
        alias="retryAfter", ge=0, le=RETRY_AFTER_MAX_MS, strict=True
    )

    def model_dump_wire(self) -> dict[str, Any]:
        return self.model_dump(by_alias=True)


class TaskReleaseData(BaseModel):
    """Mirrors protocol.rs `TaskReleaseData`."""

    model_config = ConfigDict(populate_by_name=True, serialize_by_alias=True)
    id: str
    version: int
    retry: TaskRetryDecision | None = Field(default=None)

    def model_dump_wire(self) -> dict[str, Any]:
        return self.model_dump(by_alias=True, exclude_none=True)


class TaskSuspendData(BaseModel):
    """Mirrors protocol.rs `TaskSuspendData`.

    `actions` is a list of register-callback dicts:
    [{"awaiter": parent_id, "awaited": child_id}, ...]
    """

    model_config = ConfigDict(populate_by_name=True, serialize_by_alias=True)
    id: str
    version: int
    actions: list[dict[str, Any]] = Field(default_factory=list)


class TaskHeartbeatItem(BaseModel):
    """Single item in a heartbeat batch."""

    model_config = ConfigDict(populate_by_name=True, serialize_by_alias=True)
    id: str
    version: int


class TaskHeartbeatData(BaseModel):
    """Mirrors protocol.rs `TaskHeartbeatData`."""

    model_config = ConfigDict(populate_by_name=True, serialize_by_alias=True)
    pid: str
    tasks: list[TaskHeartbeatItem] = Field(default_factory=list)


class ScheduleCreateData(BaseModel):
    """Mirrors protocol.rs `ScheduleCreateData`."""

    model_config = ConfigDict(populate_by_name=True, serialize_by_alias=True)
    id: str
    cron: str
    promise_id: str = Field(alias="promiseId")
    promise_timeout: int = Field(alias="promiseTimeout")
    promise_param: Value = Field(default_factory=Value, alias="promiseParam")
    promise_tags: dict[str, str] = Field(default_factory=dict, alias="promiseTags")

    def to_dict(self) -> dict[str, Any]:
        d: dict[str, Any] = {
            "id": self.id,
            "cron": self.cron,
            "promiseId": self.promise_id,
            "promiseTimeout": self.promise_timeout,
        }
        param_d = self.promise_param.model_dump_wire()
        d["promiseParam"] = param_d if param_d else {}
        d["promiseTags"] = self.promise_tags
        return d


class Schedule(BaseModel):
    """Mirrors protocol.rs `Schedule`."""

    model_config = ConfigDict(populate_by_name=True, serialize_by_alias=True)
    id: str
    cron: str
    promise_id: str = Field(alias="promiseId")
    promise_timeout: int = Field(alias="promiseTimeout")
    promise_param: Value = Field(alias="promiseParam")
    promise_tags: dict[str, str] = Field(alias="promiseTags")
    created_at: int = Field(alias="createdAt")
    next_run_at: int = Field(alias="nextRunAt")
    last_run_at: int | None = Field(default=None, alias="lastRunAt")


class PromiseRegisterListenerData(BaseModel):
    """Mirrors protocol.rs `PromiseRegisterListenerData`."""

    model_config = ConfigDict(populate_by_name=True, serialize_by_alias=True)
    awaited: str
    address: str


class UnblockMsg(BaseModel):
    """Incoming unblock push message from the server."""

    model_config = ConfigDict(populate_by_name=True, serialize_by_alias=True)
    kind: str
    head: dict[str, Any]
    data: dict[str, Any]

    @property
    def promise(self) -> "DurablePromise | None":
        raw = self.data.get("promise")
        if raw is None:
            return None
        return DurablePromise.model_validate(raw)


class ExecuteMsg(BaseModel):
    """Incoming execute push message from the server."""

    model_config = ConfigDict(populate_by_name=True, serialize_by_alias=True)

    kind: str
    head: dict[str, Any]
    data: dict[str, Any]

    @property
    def task_id(self) -> str:
        return self.data["task"]["id"]

    @property
    def task_version(self) -> int:
        return self.data["task"].get("version", 0)

    @property
    def server_url(self) -> str:
        return self.head.get("serverUrl", "")
