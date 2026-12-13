"""Durable run compensation records, identities, and client operations.

The engine owns the durable record. A workflow declares a plan, executes
each action as an ordinary recorded child, and reports the observed
outcome. The engine never invokes application undo logic.
"""

from __future__ import annotations

import hashlib
from collections.abc import Callable, Mapping
from dataclasses import dataclass, field, replace
from typing import Any, Literal

from pydantic import BaseModel, ConfigDict, Field

from durable_nats_sdk.codec import Codec, JsonCodec
from durable_nats_sdk.errors import (
    COMPENSATION_ACTION_OUTCOME_CONFLICT_CODE,
    COMPENSATION_CLOSED_CODE,
    CompensationError,
    UnsupportedEnvelope,
    compensation_error_from_reply,
)
from durable_nats_sdk.network import Network, ServerError, discover_engine
from durable_nats_sdk.protection import KEY_ALIAS_HEADER
from durable_nats_sdk.wire import VERSION, DurablePromise, Envelope, Head, Value

COMPENSATION_CAPABILITY = "run.compensation.v1"
RUN_COMPENSATION_CAPABILITY = COMPENSATION_CAPABILITY
COMPENSATION_RECORD_VERSION = 1

COMPENSATION_MAX_ACTIONS = 256
COMPENSATION_ACTION_ID_MAX_BYTES = 256
COMPENSATION_TARGET_CHILD_ID_MAX_BYTES = 512
COMPENSATION_GROUP_MAX_BYTES = 128
COMPENSATION_EXTERNAL_WAIT_ID_MAX_BYTES = 512
COMPENSATION_WAIT_REASON_MAX_BYTES = 1024
COMPENSATION_EVIDENCE_MAX_BYTES = 2048
COMPENSATION_MAX_ALLOWED_RESOLUTIONS = 16
COMPENSATION_RESOLUTION_MAX_BYTES = 64
COMPENSATION_MAX_ORDER = 4_294_967_295

DEFAULT_ALLOWED_RESOLUTIONS = ("mark_completed", "mark_failed", "retry")

COMPENSATION_UNKNOWN_HEADER = "workflow:compensation-outcome"
COMPENSATION_UNKNOWN_EVIDENCE_HEADER = "workflow:compensation-evidence"

CompensationPhase = Literal[
    "declared",
    "running",
    "waiting",
    "needs_intervention",
    "completed",
    "compensation_failed",
    "interrupted",
]
CompensationOutcome = Literal["completed", "compensation_failed", "interrupted"]
CompensationActionOutcome = Literal["completed", "failed", "unknown"]
CompensationResolutionOutcome = Literal["completed", "failed"]
CompensationActionState = Literal[
    "not_started", "in_progress", "completed", "failed", "unknown"
]
CompensationInterventionStatus = Literal["open", "resolved"]
CompensationRunStatus = Literal[
    "completed", "failed", "needs_intervention", "waiting", "interrupted", "open"
]


class CompensationActionUnknownError(Exception):
    """Throw from a compensation action when its effect cannot be classified."""

    def __init__(self, message: str, evidence: str | None = None) -> None:
        super().__init__(message)
        self.evidence = evidence


@dataclass(frozen=True, slots=True)
class CompensationUnknownMarker:
    unknown: bool
    evidence: str | None = None


def _validate_text(name: str, value: object, *, maximum: int, allow_empty: bool) -> str:
    if not isinstance(value, str):
        raise TypeError(f"{name} must be a string")
    if not allow_empty and not value:
        raise ValueError(f"{name} must not be empty")
    if "\x00" in value:
        raise ValueError(f"{name} must not contain null bytes")
    if len(value.encode("utf-8")) > maximum:
        raise ValueError(f"{name} must be at most {maximum} bytes")
    return value


def validate_compensation_evidence(evidence: object) -> str | None:
    if evidence is None or evidence == "":
        return None
    return _validate_text(
        "evidence",
        evidence,
        maximum=COMPENSATION_EVIDENCE_MAX_BYTES,
        allow_empty=True,
    )


def compensation_unknown_failure(
    message: str,
    evidence: str | None = None,
) -> dict[str, Any]:
    checked = validate_compensation_evidence(evidence)
    return {
        "name": "CompensationActionUnknownError",
        "message": message,
        "detail": {
            "compensationOutcome": "unknown",
            **({"evidence": checked} if checked is not None else {}),
        },
    }


def compensation_unknown_from_failure(value: object) -> CompensationUnknownMarker:
    if not isinstance(value, Mapping):
        return CompensationUnknownMarker(unknown=False)
    detail = value.get("detail")
    if not isinstance(detail, Mapping):
        return CompensationUnknownMarker(unknown=False)
    if detail.get("compensationOutcome") != "unknown":
        return CompensationUnknownMarker(unknown=False)
    try:
        evidence = validate_compensation_evidence(detail.get("evidence"))
    except (TypeError, ValueError):
        evidence = None
    return CompensationUnknownMarker(unknown=True, evidence=evidence)


def _update_part(digest: Any, value: str) -> None:
    raw = value.encode("utf-8")
    digest.update(len(raw).to_bytes(8, "little"))
    digest.update(raw)


def compensation_action_id(run_id: str, target_child_id: str, action_key: str) -> str:
    """Stable action identity derived from run, child, and application key."""
    digest = hashlib.sha256()
    digest.update(b"compensation-action-v1\x00")
    _update_part(digest, run_id)
    _update_part(digest, target_child_id)
    _update_part(digest, action_key)
    return f"compensation-action-v1:{digest.hexdigest()}"


def compensation_child_id(run_id: str, action_id: str) -> str:
    """Reserved recorded-child id for one run and action."""
    digest = hashlib.sha256()
    digest.update(b"compensation-child-v1\x00")
    _update_part(digest, run_id)
    _update_part(digest, action_id)
    return f"{run_id}/compensation/{digest.hexdigest()}"


def compensation_unknown_value(evidence: str | None = None) -> Value:
    headers = {COMPENSATION_UNKNOWN_HEADER: "unknown"}
    checked = validate_compensation_evidence(evidence)
    if checked is not None:
        headers[COMPENSATION_UNKNOWN_EVIDENCE_HEADER] = checked
    return Value(headers=headers)


def is_compensation_unknown_value(value: Value | None) -> bool:
    return (
        isinstance(value, Value)
        and (value.headers or {}).get(COMPENSATION_UNKNOWN_HEADER) == "unknown"
    )


def compensation_unknown_evidence(value: Value | None) -> str | None:
    if not isinstance(value, Value):
        return None
    evidence = (value.headers or {}).get(COMPENSATION_UNKNOWN_EVIDENCE_HEADER)
    return evidence if isinstance(evidence, str) and evidence else None


class CompensationFailure(BaseModel):
    model_config = ConfigDict(populate_by_name=True, extra="ignore")

    child_id: str | None = Field(default=None, alias="childId")
    value: Value = Field(default_factory=Value)

    @property
    def childId(self) -> str | None:
        return self.child_id

    def __repr__(self) -> str:
        # Values may be protected ciphertext. Do not render them in logs.
        return f"{type(self).__name__}(child_id={self.child_id!r}, value=<redacted>)"


class CompensationFailureInput(BaseModel):
    model_config = ConfigDict(populate_by_name=True, extra="ignore")

    child_id: str | None = Field(default=None, alias="childId")
    value: Value = Field(default_factory=Value)

    @property
    def childId(self) -> str | None:
        return self.child_id

    def __repr__(self) -> str:
        return f"{type(self).__name__}(child_id={self.child_id!r}, value=<redacted>)"


class CompensationActionReportRecord(BaseModel):
    model_config = ConfigDict(populate_by_name=True, extra="ignore")

    outcome: str
    failure: CompensationFailure | None = None
    evidence: str | None = None
    pid: str = ""
    version: int = 0
    reported_at: int = Field(default=0, alias="reportedAt")

    @property
    def reportedAt(self) -> int:
        return self.reported_at


class CompensationAction(BaseModel):
    model_config = ConfigDict(populate_by_name=True, extra="ignore")

    action_id: str = Field(alias="actionId")
    target_child_id: str = Field(alias="targetChildId")
    compensation_child_id: str = Field(alias="compensationChildId")
    declaration_index: int = Field(default=0, alias="declarationIndex")
    order: int = 0
    group: str | None = None
    state: str = "not_started"
    outcome: str | None = None
    failure: CompensationFailure | None = None
    evidence: str | None = None
    started: bool = False
    reports: list[CompensationActionReportRecord] = Field(default_factory=list)
    reported_at: int | None = Field(default=None, alias="reportedAt")
    external_wait_id: str | None = Field(default=None, alias="externalWaitId")
    wait_reason: str | None = Field(default=None, alias="waitReason")
    allowed_resolutions: list[str] | None = Field(
        default=None, alias="allowedResolutions"
    )

    @property
    def actionId(self) -> str:
        return self.action_id

    @property
    def targetChildId(self) -> str:
        return self.target_child_id

    @property
    def compensationChildId(self) -> str:
        return self.compensation_child_id

    @property
    def declarationIndex(self) -> int:
        return self.declaration_index

    @property
    def externalWaitId(self) -> str | None:
        return self.external_wait_id

    @property
    def waitReason(self) -> str | None:
        return self.wait_reason

    @property
    def allowedResolutions(self) -> list[str] | None:
        return self.allowed_resolutions


class CompensationIntervention(BaseModel):
    model_config = ConfigDict(populate_by_name=True, extra="ignore")

    action_id: str = Field(alias="actionId")
    failure: CompensationFailure = Field(default_factory=CompensationFailure)
    evidence: str | None = None
    allowed_resolutions: list[str] = Field(
        default_factory=list, alias="allowedResolutions"
    )
    external_wait_id: str | None = Field(default=None, alias="externalWaitId")
    status: str = "open"
    opened_at: int = Field(default=0, alias="openedAt")
    resolution: str | None = None
    resolution_evidence: str | None = Field(default=None, alias="resolutionEvidence")
    resolved_at: int | None = Field(default=None, alias="resolvedAt")
    intent_digest: str = Field(default="", alias="intentDigest")
    resolution_digest: str | None = Field(default=None, alias="resolutionDigest")

    @property
    def actionId(self) -> str:
        return self.action_id

    @property
    def allowedResolutions(self) -> list[str]:
        return self.allowed_resolutions

    @property
    def externalWaitId(self) -> str | None:
        return self.external_wait_id

    @property
    def openedAt(self) -> int:
        return self.opened_at

    @property
    def resolutionEvidence(self) -> str | None:
        return self.resolution_evidence

    @property
    def resolvedAt(self) -> int | None:
        return self.resolved_at


class CompensationRecord(BaseModel):
    model_config = ConfigDict(populate_by_name=True, extra="ignore")

    version: int = 1
    id: str
    phase: str
    outcome: str | None = None
    original_failure: CompensationFailure = Field(
        default_factory=CompensationFailure, alias="originalFailure"
    )
    actions: list[CompensationAction] = Field(default_factory=list)
    intervention: CompensationIntervention | None = None
    interventions: list[CompensationIntervention] = Field(default_factory=list)
    blocking_action_id: str | None = Field(default=None, alias="blockingActionId")
    external_wait_id: str | None = Field(default=None, alias="externalWaitId")
    wait_reason: str | None = Field(default=None, alias="waitReason")
    intent_digest: str = Field(default="", alias="intentDigest")
    created_at: int = Field(default=0, alias="createdAt")
    updated_at: int = Field(default=0, alias="updatedAt")
    terminal_at: int | None = Field(default=None, alias="terminalAt")
    root_state: str = Field(default="pending", alias="rootState")
    settled_at: int | None = Field(default=None, alias="settledAt")

    @property
    def originalFailure(self) -> CompensationFailure:
        return self.original_failure

    @property
    def blockingActionId(self) -> str | None:
        return self.blocking_action_id

    @property
    def externalWaitId(self) -> str | None:
        return self.external_wait_id

    @property
    def waitReason(self) -> str | None:
        return self.wait_reason

    @property
    def intentDigest(self) -> str:
        return self.intent_digest

    @property
    def createdAt(self) -> int:
        return self.created_at

    @property
    def updatedAt(self) -> int:
        return self.updated_at

    @property
    def terminalAt(self) -> int | None:
        return self.terminal_at

    @property
    def rootState(self) -> str:
        return self.root_state

    @property
    def settledAt(self) -> int | None:
        return self.settled_at


@dataclass(frozen=True, slots=True)
class CompensationResult:
    compensation: CompensationRecord
    promise: DurablePromise
    created: bool | None = None

    @property
    def record(self) -> CompensationRecord:
        return self.compensation

    @property
    def root_promise(self) -> DurablePromise:
        return self.promise


@dataclass(frozen=True, slots=True)
class CompensationResolutionResult(CompensationResult):
    action_id: str = ""
    resolution: str = ""
    action_outcome: CompensationResolutionOutcome | None = None
    intervention: CompensationIntervention | None = None


@dataclass(frozen=True, slots=True)
class CompensationResolutionView:
    action_id: str
    resolution: str
    evidence: str | None = None
    action_outcome: CompensationResolutionOutcome | None = None
    resolved_at: int | None = None


@dataclass(frozen=True, slots=True)
class CompensationRunResult(CompensationResult):
    status: CompensationRunStatus = "open"
    phase: CompensationPhase = "declared"
    needs_intervention: CompensationIntervention | None = None
    resolution: CompensationResolutionView | None = None


class CompensationActionInput(BaseModel):
    model_config = ConfigDict(populate_by_name=True, extra="ignore")

    action_id: str = Field(alias="actionId")
    target_child_id: str = Field(alias="targetChildId")
    order: int | None = None
    group: str | None = None

    @property
    def actionId(self) -> str:
        return self.action_id

    @property
    def targetChildId(self) -> str:
        return self.target_child_id


@dataclass(frozen=True, slots=True)
class CompensationActionObservation:
    outcome: CompensationActionOutcome
    value: Any = None
    error: BaseException | None = None


@dataclass(frozen=True, slots=True)
class CompensationActionDefinition:
    action_key: str
    target_child_id: str
    run: Callable[..., Any]
    args: tuple[Any, ...] = ()
    kwargs: Mapping[str, Any] = field(default_factory=dict)
    order: int | None = None
    group: str | None = None
    allowed_resolutions: tuple[str, ...] | None = None
    evidence: str | Callable[[CompensationActionObservation], str | None] | None = None
    retry: Any = None
    idempotent: bool | None = None
    fn_name: str | None = None


@dataclass(frozen=True, slots=True)
class ResolvedCompensationAction:
    action_key: str
    target_child_id: str
    run: Callable[..., Any]
    action_id: str
    args: tuple[Any, ...] = ()
    kwargs: Mapping[str, Any] = field(default_factory=dict)
    order: int | None = None
    group: str | None = None
    allowed_resolutions: tuple[str, ...] | None = None
    evidence: str | Callable[[CompensationActionObservation], str | None] | None = None
    retry: Any = None
    idempotent: bool | None = None
    fn_name: str | None = None


def validate_compensation_action_id(action_id: str) -> str:
    return _validate_text(
        "actionId",
        action_id,
        maximum=COMPENSATION_ACTION_ID_MAX_BYTES,
        allow_empty=False,
    )


def validate_compensation_action_input(
    action: CompensationActionInput,
) -> CompensationActionInput:
    validate_compensation_action_id(action.action_id)
    _validate_text(
        "targetChildId",
        action.target_child_id,
        maximum=COMPENSATION_TARGET_CHILD_ID_MAX_BYTES,
        allow_empty=False,
    )
    if action.order is not None:
        if isinstance(action.order, bool) or not isinstance(action.order, int):
            raise TypeError("order must be a non-negative integer")
        if action.order < 0:
            raise ValueError("order must be a non-negative integer")
        if action.order > COMPENSATION_MAX_ORDER:
            raise ValueError(f"order must be at most {COMPENSATION_MAX_ORDER}")
    if action.group is not None:
        _validate_text(
            "group",
            action.group,
            maximum=COMPENSATION_GROUP_MAX_BYTES,
            allow_empty=True,
        )
    return action


def validate_compensation_actions(
    actions: list[CompensationActionInput] | tuple[CompensationActionInput, ...],
) -> None:
    if len(actions) > COMPENSATION_MAX_ACTIONS:
        raise ValueError(
            f"compensation plan must contain at most {COMPENSATION_MAX_ACTIONS} actions"
        )
    for action in actions:
        validate_compensation_action_input(action)


def validate_allowed_resolutions(values: list[str] | tuple[str, ...] | None) -> None:
    if values is None:
        return
    if len(values) > COMPENSATION_MAX_ALLOWED_RESOLUTIONS:
        raise ValueError(
            "allowedResolutions must contain at most "
            f"{COMPENSATION_MAX_ALLOWED_RESOLUTIONS} entries"
        )
    for value in values:
        _validate_text(
            "allowedResolutions entry",
            value,
            maximum=COMPENSATION_RESOLUTION_MAX_BYTES,
            allow_empty=False,
        )


def _validate_failure(
    value: CompensationFailureInput, field_name: str
) -> CompensationFailureInput:
    if not isinstance(value, CompensationFailureInput):
        if isinstance(value, Mapping):
            value = CompensationFailureInput.model_validate(value)
        else:
            raise TypeError(f"{field_name} must be a compensation failure")
    if value.child_id is not None:
        _validate_text(
            f"{field_name}.childId",
            value.child_id,
            maximum=COMPENSATION_TARGET_CHILD_ID_MAX_BYTES,
            allow_empty=False,
        )
    if not isinstance(value.value, Value):
        value = value.model_copy(update={"value": Value.model_validate(value.value)})
    return value


def _validate_record_version(record_version: int) -> int:
    if isinstance(record_version, bool) or not isinstance(record_version, int):
        raise TypeError("recordVersion must be a positive integer")
    if record_version < 1:
        raise ValueError("recordVersion must be a positive integer")
    return record_version


def _validate_lease_version(version: int) -> int:
    if isinstance(version, bool) or not isinstance(version, int):
        raise TypeError("version must be a non-negative integer")
    if version < 0:
        raise ValueError("version must be a non-negative integer")
    return version


def _failure_wire(failure: CompensationFailureInput) -> dict[str, Any]:
    data: dict[str, Any] = {}
    if failure.child_id is not None:
        data["childId"] = failure.child_id
    data["value"] = failure.value.model_dump(by_alias=True, exclude_none=True)
    return data


def _result(response: Any) -> CompensationResult:
    raw = response.data.get("compensation")
    record = (
        raw
        if isinstance(raw, CompensationRecord)
        else CompensationRecord.model_validate(raw)
    )
    promise = DurablePromise.model_validate(response.data["promise"])
    created = response.data.get("created") if "created" in response.data else None
    return CompensationResult(compensation=record, promise=promise, created=created)


def compensation_run_result(result: CompensationResult) -> CompensationRunResult:
    record = result.record
    intervention = record.intervention
    open_intervention = (
        intervention
        if intervention is not None and intervention.status == "open"
        else None
    )
    status: CompensationRunStatus
    if record.outcome == "completed":
        status = "completed"
    elif record.outcome == "compensation_failed":
        status = "failed"
    elif record.outcome == "interrupted":
        status = "interrupted"
    elif open_intervention is not None:
        status = "needs_intervention"
    elif record.phase == "waiting":
        status = "waiting"
    else:
        status = "open"
    resolved = None
    if (
        intervention is not None
        and intervention.status == "resolved"
        and intervention.resolution is not None
    ):
        action = next(
            (
                candidate
                for candidate in record.actions
                if candidate.action_id == intervention.action_id
            ),
            None,
        )
        recorded_outcome = None
        if action is not None:
            if action.outcome in ("completed", "failed"):
                recorded_outcome = action.outcome
            elif action.state in ("completed", "failed"):
                recorded_outcome = action.state
        resolved = CompensationResolutionView(
            action_id=intervention.action_id,
            resolution=intervention.resolution,
            evidence=intervention.resolution_evidence,
            action_outcome=recorded_outcome,
            resolved_at=intervention.resolved_at,
        )
    return CompensationRunResult(
        compensation=record,
        promise=result.promise,
        created=result.created,
        status=status,
        phase=record.phase,
        needs_intervention=open_intervention,
        resolution=resolved,
    )


class CompensationPlan:
    """Immutable builder for a deterministic compensation plan."""

    def __init__(
        self, definitions: tuple[CompensationActionDefinition, ...] = ()
    ) -> None:
        self._definitions = tuple(definitions)

    @classmethod
    def empty(cls) -> CompensationPlan:
        return cls()

    @classmethod
    def from_actions(
        cls, actions: list[CompensationActionDefinition]
    ) -> CompensationPlan:
        return cls(
            tuple(replace(action, kwargs=dict(action.kwargs)) for action in actions)
        )

    def add(
        self,
        action_key: str | CompensationActionDefinition,
        target_child_id: str | None = None,
        run: Callable[..., Any] | None = None,
        *,
        args: tuple[Any, ...] = (),
        kwargs: Mapping[str, Any] | None = None,
        order: int | None = None,
        group: str | None = None,
        allowed_resolutions: list[str] | tuple[str, ...] | None = None,
        evidence: str
        | Callable[[CompensationActionObservation], str | None]
        | None = None,
        retry: Any = None,
        idempotent: bool | None = None,
        fn_name: str | None = None,
    ) -> CompensationPlan:
        if isinstance(action_key, CompensationActionDefinition):
            definition = replace(action_key, kwargs=dict(action_key.kwargs))
        else:
            if target_child_id is None or run is None:
                raise TypeError("action key, target child id, and run are required")
            definition = CompensationActionDefinition(
                action_key=action_key,
                target_child_id=target_child_id,
                run=run,
                args=tuple(args),
                kwargs=dict(kwargs or {}),
                order=order,
                group=group,
                allowed_resolutions=(
                    tuple(allowed_resolutions)
                    if allowed_resolutions is not None
                    else None
                ),
                evidence=evidence,
                retry=retry,
                idempotent=idempotent,
                fn_name=fn_name,
            )
        return CompensationPlan((*self._definitions, definition))

    def parallel(
        self,
        group: str,
        actions: list[CompensationActionDefinition],
    ) -> CompensationPlan:
        _validate_text(
            "group",
            group,
            maximum=COMPENSATION_GROUP_MAX_BYTES,
            allow_empty=True,
        )
        grouped = tuple(
            CompensationActionDefinition(
                action_key=action.action_key,
                target_child_id=action.target_child_id,
                run=action.run,
                args=action.args,
                kwargs=dict(action.kwargs),
                order=action.order,
                group=group,
                allowed_resolutions=action.allowed_resolutions,
                evidence=action.evidence,
                retry=action.retry,
                idempotent=action.idempotent,
                fn_name=action.fn_name,
            )
            for action in actions
        )
        return CompensationPlan((*self._definitions, *grouped))

    group = parallel

    def resolve(self, run_id: str) -> tuple[ResolvedCompensationAction, ...]:
        if len(self._definitions) > COMPENSATION_MAX_ACTIONS:
            raise ValueError(
                f"compensation plan must contain at most {COMPENSATION_MAX_ACTIONS} actions"
            )
        resolved: list[ResolvedCompensationAction] = []
        for action in self._definitions:
            if not action.action_key:
                raise ValueError("actionKey must not be empty")
            if not action.target_child_id:
                raise ValueError("targetChildId must not be empty")
            if not callable(action.run):
                raise TypeError("compensation action run must be callable")
            if isinstance(action.evidence, str):
                _validate_text(
                    "evidence",
                    action.evidence,
                    maximum=COMPENSATION_EVIDENCE_MAX_BYTES,
                    allow_empty=True,
                )
            if action.allowed_resolutions is not None:
                validate_allowed_resolutions(action.allowed_resolutions)
            action_id = compensation_action_id(
                run_id, action.target_child_id, action.action_key
            )
            validate_compensation_action_id(action_id)
            resolved.append(
                ResolvedCompensationAction(
                    action_key=action.action_key,
                    target_child_id=action.target_child_id,
                    run=action.run,
                    action_id=action_id,
                    args=tuple(action.args),
                    kwargs=dict(action.kwargs),
                    order=action.order,
                    group=action.group,
                    allowed_resolutions=action.allowed_resolutions,
                    evidence=action.evidence,
                    retry=action.retry,
                    idempotent=action.idempotent,
                    fn_name=action.fn_name,
                )
            )
        validate_compensation_actions(
            [
                CompensationActionInput(
                    actionId=action.action_id,
                    targetChildId=action.target_child_id,
                    order=action.order,
                    group=action.group,
                )
                for action in resolved
            ]
        )
        return tuple(resolved)


def compensation_plan() -> CompensationPlan:
    return CompensationPlan.empty()


async def require_compensation_capability(
    network: object,
    *,
    capabilities: frozenset[str] | None = None,
    discover_capabilities: Callable[[], Any] | None = None,
) -> None:
    """Require the responding engine to advertise ``run.compensation.v1``."""
    from durable_nats_sdk.errors import EngineIncompatibleError

    current = network
    seen: set[int] = set()
    while current is not None and id(current) not in seen:
        seen.add(id(current))
        supports = getattr(current, "supports", None)
        if callable(supports):
            if supports(COMPENSATION_CAPABILITY):
                return
            raise EngineIncompatibleError(
                f"compensation requires engine capability {COMPENSATION_CAPABILITY}",
                missing_capabilities=frozenset({COMPENSATION_CAPABILITY}),
            )
        current = getattr(current, "unobserved", None) or getattr(
            current, "_inner", None
        )
    if capabilities is not None and COMPENSATION_CAPABILITY in capabilities:
        return
    if capabilities is None:
        if discover_capabilities is not None:
            discovered = await discover_capabilities()
        else:
            discovered = (await discover_engine(network)).capabilities
        if discovered is not None and COMPENSATION_CAPABILITY in discovered:
            return
    raise EngineIncompatibleError(
        f"compensation requires engine capability {COMPENSATION_CAPABILITY}",
        missing_capabilities=frozenset({COMPENSATION_CAPABILITY}),
    )


class Compensations:
    """Namespace for durable run compensation operations."""

    def __init__(self, network: Network, codec: Codec | None = None) -> None:
        self._network = network
        self._codec = codec

    def _seal_failure(
        self,
        failure: CompensationFailureInput,
        run_id: str,
        *,
        bound_promise_id: str | None = None,
    ) -> CompensationFailureInput:
        codec = self._codec
        if codec is None or not getattr(codec, "protected", False):
            return failure
        promise_id = bound_promise_id or failure.child_id or run_id
        headers = failure.value.headers or {}
        if (
            isinstance(headers.get(KEY_ALIAS_HEADER), str)
            and isinstance(failure.value.data, str)
            and failure.value.data != ""
        ):
            codec.decode(
                failure.value,
                promise_id=promise_id,
                field="value",
                outcome="rejected",
            )
            return failure
        if failure.value.data is None or failure.value.data == "":
            logical: Any = None
        else:
            try:
                logical = JsonCodec().decode(failure.value)
            except Exception:
                raise UnsupportedEnvelope(
                    "invalid_value",
                    origin=getattr(codec, "origin", None),
                    field="value",
                    promise_id=promise_id,
                ) from None
        return failure.model_copy(
            update={
                "value": codec.encode_failure(
                    logical,
                    error_kind="application",
                    promise_id=promise_id,
                    field="value",
                )
            }
        )

    async def _send(self, kind: str, data: dict[str, Any], run_id: str) -> Any:
        envelope = Envelope(
            kind=kind,
            head=Head(corrId="", version=VERSION),
            data=data,
        )
        try:
            return await self._network.send(envelope)
        except ServerError as exc:
            typed = isinstance(exc, CompensationError)
            if typed and (
                exc.record is not None
                or kind == "compensation.get"
                or exc.code == "not_found"
            ):
                raise
            mapped = (
                exc
                if typed
                else compensation_error_from_reply(exc.status, kind, exc.data)
            )
            if mapped is None:
                raise
            if (
                mapped.record is None
                and kind != "compensation.get"
                and mapped.code != "not_found"
            ):
                try:
                    current = await self.get(run_id)
                    mapped.record = current.record
                    mapped.compensation = current.record
                except Exception:  # noqa: BLE001, S110
                    pass
            raise mapped from exc

    async def begin(
        self,
        id: str,
        *,
        pid: str,
        version: int,
        original_failure: CompensationFailureInput,
        actions: list[CompensationActionInput],
        record_version: int = COMPENSATION_RECORD_VERSION,
    ) -> CompensationResult:
        record_version = _validate_record_version(record_version)
        checked_actions = [
            action
            if isinstance(action, CompensationActionInput)
            else CompensationActionInput.model_validate(action)
            for action in actions
        ]
        if not checked_actions:
            raise ValueError(
                "compensation plan requires at least one action; with "
                "nothing to undo, raise the original failure instead"
            )
        validate_compensation_actions(checked_actions)
        checked_failure = self._seal_failure(
            _validate_failure(original_failure, "originalFailure"),
            id,
            bound_promise_id=id,
        )
        data = {
            "id": id,
            "pid": _validate_text("pid", pid, maximum=256, allow_empty=False),
            "version": _validate_lease_version(version),
            "recordVersion": record_version,
            "originalFailure": _failure_wire(checked_failure),
            "actions": [
                {
                    "actionId": action.action_id,
                    "targetChildId": action.target_child_id,
                    **({"order": action.order} if action.order is not None else {}),
                    **({"group": action.group} if action.group is not None else {}),
                }
                for action in checked_actions
            ],
        }
        response = await self._send("compensation.begin", data, id)
        result = _result(response)
        return CompensationResult(
            compensation=result.record,
            promise=result.promise,
            created=response.data.get("created") is True,
        )

    async def report_action(
        self,
        id: str,
        *,
        pid: str,
        version: int,
        action_id: str,
        outcome: CompensationActionOutcome | None = None,
        failure: CompensationFailureInput | None = None,
        evidence: str | None = None,
        external_wait_id: str | None = None,
        wait_reason: str | None = None,
        allowed_resolutions: list[str] | None = None,
    ) -> CompensationResult:
        validate_compensation_action_id(action_id)
        if outcome is not None and outcome not in ("completed", "failed", "unknown"):
            raise ValueError(f"unknown compensation action outcome: {outcome!r}")
        checked_evidence = (
            _validate_text(
                "evidence",
                evidence,
                maximum=COMPENSATION_EVIDENCE_MAX_BYTES,
                allow_empty=True,
            )
            if evidence is not None
            else None
        )
        checked_wait_id = (
            _validate_text(
                "externalWaitId",
                external_wait_id,
                maximum=COMPENSATION_EXTERNAL_WAIT_ID_MAX_BYTES,
                allow_empty=False,
            )
            if external_wait_id is not None
            else None
        )
        checked_wait_reason = (
            _validate_text(
                "waitReason",
                wait_reason,
                maximum=COMPENSATION_WAIT_REASON_MAX_BYTES,
                allow_empty=True,
            )
            if wait_reason is not None
            else None
        )
        validate_allowed_resolutions(allowed_resolutions)
        data: dict[str, Any] = {
            "id": id,
            "pid": _validate_text("pid", pid, maximum=256, allow_empty=False),
            "version": _validate_lease_version(version),
            "actionId": action_id,
        }
        if outcome is not None:
            data["outcome"] = outcome
        if failure is not None:
            data["failure"] = _failure_wire(
                self._seal_failure(_validate_failure(failure, "failure"), id)
            )
        if checked_evidence is not None:
            data["evidence"] = checked_evidence
        if checked_wait_id is not None:
            data["externalWaitId"] = checked_wait_id
        if checked_wait_reason is not None:
            data["waitReason"] = checked_wait_reason
        if allowed_resolutions is not None:
            data["allowedResolutions"] = list(allowed_resolutions)
        response = await self._send("compensation.action_report", data, id)
        return _result(response)

    async def report(self, id: str, **kwargs: Any) -> CompensationResult:
        return await self.report_action(id, **kwargs)

    async def open_intervention(
        self,
        id: str,
        *,
        pid: str,
        version: int,
        action_id: str,
        failure: CompensationFailureInput,
        evidence: str | None = None,
        allowed_resolutions: list[str] | None = None,
        external_wait_id: str | None = None,
    ) -> CompensationResult:
        validate_compensation_action_id(action_id)
        checked_failure = self._seal_failure(
            _validate_failure(failure, "failure"),
            id,
        )
        checked_evidence = (
            _validate_text(
                "evidence",
                evidence,
                maximum=COMPENSATION_EVIDENCE_MAX_BYTES,
                allow_empty=True,
            )
            if evidence is not None
            else None
        )
        checked_wait_id = (
            _validate_text(
                "externalWaitId",
                external_wait_id,
                maximum=COMPENSATION_EXTERNAL_WAIT_ID_MAX_BYTES,
                allow_empty=False,
            )
            if external_wait_id is not None
            else None
        )
        effective_resolutions = (
            list(DEFAULT_ALLOWED_RESOLUTIONS)
            if allowed_resolutions is None
            else list(allowed_resolutions)
        )
        validate_allowed_resolutions(effective_resolutions)
        data: dict[str, Any] = {
            "id": id,
            "pid": _validate_text("pid", pid, maximum=256, allow_empty=False),
            "version": _validate_lease_version(version),
            "actionId": action_id,
            "failure": _failure_wire(checked_failure),
        }
        if checked_evidence is not None:
            data["evidence"] = checked_evidence
        data["allowedResolutions"] = effective_resolutions
        if checked_wait_id is not None:
            data["externalWaitId"] = checked_wait_id
        response = await self._send("compensation.intervention_open", data, id)
        return _result(response)

    async def resolve(
        self,
        id: str,
        *,
        action_id: str,
        resolution: str,
        evidence: str | None = None,
        action_outcome: CompensationResolutionOutcome | None = None,
    ) -> CompensationResolutionResult:
        validate_compensation_action_id(action_id)
        checked_resolution = _validate_text(
            "resolution",
            resolution,
            maximum=COMPENSATION_RESOLUTION_MAX_BYTES,
            allow_empty=False,
        )
        if action_outcome is not None and action_outcome not in (
            "completed",
            "failed",
        ):
            raise ValueError(
                "resolution actionOutcome must be completed or failed: "
                f"{action_outcome!r}"
            )
        checked_evidence = (
            _validate_text(
                "evidence",
                evidence,
                maximum=COMPENSATION_EVIDENCE_MAX_BYTES,
                allow_empty=True,
            )
            if evidence is not None
            else None
        )
        data: dict[str, Any] = {
            "id": id,
            "actionId": action_id,
            "resolution": checked_resolution,
        }
        if checked_evidence is not None:
            data["evidence"] = checked_evidence
        if action_outcome is not None:
            data["actionOutcome"] = action_outcome
        response = await self._send("compensation.resolve", data, id)
        result = _result(response)
        intervention = result.record.intervention
        if intervention is None:
            raise TypeError("compensation response has no intervention")
        retained = [
            candidate
            for candidate in result.record.interventions
            if candidate.action_id == action_id
            and candidate.status == "resolved"
            and candidate.resolution == checked_resolution
            and (candidate.resolution_evidence or None) == (checked_evidence or None)
        ]
        if retained:
            intervention = retained[-1]
        return CompensationResolutionResult(
            compensation=result.record,
            promise=result.promise,
            created=result.created,
            action_id=action_id,
            resolution=checked_resolution,
            action_outcome=action_outcome,
            intervention=intervention,
        )

    async def get(self, id: str) -> CompensationResult:
        response = await self._send("compensation.get", {"id": id}, id)
        return _result(response)


__all__ = [
    "COMPENSATION_ACTION_ID_MAX_BYTES",
    "COMPENSATION_ACTION_OUTCOME_CONFLICT_CODE",
    "COMPENSATION_CAPABILITY",
    "COMPENSATION_CLOSED_CODE",
    "COMPENSATION_EVIDENCE_MAX_BYTES",
    "COMPENSATION_EXTERNAL_WAIT_ID_MAX_BYTES",
    "COMPENSATION_GROUP_MAX_BYTES",
    "COMPENSATION_MAX_ACTIONS",
    "COMPENSATION_MAX_ALLOWED_RESOLUTIONS",
    "COMPENSATION_MAX_ORDER",
    "COMPENSATION_RECORD_VERSION",
    "COMPENSATION_RESOLUTION_MAX_BYTES",
    "COMPENSATION_TARGET_CHILD_ID_MAX_BYTES",
    "COMPENSATION_UNKNOWN_EVIDENCE_HEADER",
    "COMPENSATION_UNKNOWN_HEADER",
    "COMPENSATION_WAIT_REASON_MAX_BYTES",
    "DEFAULT_ALLOWED_RESOLUTIONS",
    "RUN_COMPENSATION_CAPABILITY",
    "CompensationAction",
    "CompensationActionDefinition",
    "CompensationActionInput",
    "CompensationActionObservation",
    "CompensationActionOutcome",
    "CompensationActionReportRecord",
    "CompensationActionState",
    "CompensationActionUnknownError",
    "CompensationError",
    "CompensationFailure",
    "CompensationFailureInput",
    "CompensationIntervention",
    "CompensationInterventionStatus",
    "CompensationOutcome",
    "CompensationPhase",
    "CompensationPlan",
    "CompensationRecord",
    "CompensationResolutionOutcome",
    "CompensationResolutionResult",
    "CompensationResolutionView",
    "CompensationResult",
    "CompensationRunResult",
    "CompensationRunStatus",
    "CompensationUnknownMarker",
    "Compensations",
    "ResolvedCompensationAction",
    "compensation_action_id",
    "compensation_child_id",
    "compensation_error_from_reply",
    "compensation_plan",
    "compensation_run_result",
    "compensation_unknown_evidence",
    "compensation_unknown_failure",
    "compensation_unknown_from_failure",
    "compensation_unknown_value",
    "is_compensation_unknown_value",
    "require_compensation_capability",
    "validate_allowed_resolutions",
    "validate_compensation_action_id",
    "validate_compensation_action_input",
    "validate_compensation_actions",
    "validate_compensation_evidence",
]
