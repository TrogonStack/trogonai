"""Offline coverage for durable run compensation."""

from __future__ import annotations

import asyncio
import json
from typing import Any

import pytest

import durable_nats_sdk.compensation as comp
from durable_nats_sdk.client import Client
from durable_nats_sdk.codec import JsonCodec, ProtectedCodec
from durable_nats_sdk.context import Context
from durable_nats_sdk.errors import (
    CompensationActionNotFoundError,
    CompensationActionOutcomeConflictError,
    CompensationClosedError,
    CompensationError,
    CompensationInterventionConflictError,
    CompensationLeaseHolderMismatchError,
    CompensationNotAcquiredError,
    CompensationNotFoundError,
    CompensationOpenError,
    CompensationPlanConflictError,
    CompensationRunNotPendingError,
    EngineIncompatibleError,
    InvalidCompensationPlanError,
    InvalidResolutionError,
    ResolutionConflictError,
    UnsupportedCompensationVersionError,
    UnsupportedEnvelope,
)
from durable_nats_sdk.events import HandlerFinished, HandlerOutcome
from durable_nats_sdk.local_network import LocalNetwork
from durable_nats_sdk.network import Network, ServerError
from durable_nats_sdk.protection import KeyEntry, PayloadProtection
from durable_nats_sdk.replay import replay
from durable_nats_sdk.report import CallKind, NewEffect
from durable_nats_sdk.retry import ExponentialRetry, NeverRetry
from durable_nats_sdk.wire import (
    VERSION,
    DurablePromise,
    Envelope,
    Head,
    ResponseEnvelope,
    ResponseHead,
    Value,
)
from durable_nats_sdk.worker import Worker

pytestmark = pytest.mark.asyncio

CODEC = JsonCodec()
RUN_TIMEOUT_MS = 60_000


def _head() -> Head:
    return Head(corrId="", version=VERSION)


def _envelope(kind: str, data: dict[str, Any]) -> Envelope:
    return Envelope(kind=kind, head=_head(), data=data)


def _promise(
    run_id: str, state: str = "pending", value: Value | None = None
) -> DurablePromise:
    return DurablePromise(
        id=run_id,
        state=state,
        param=Value(),
        value=value if value is not None else Value(),
        tags={},
        timeoutAt=10_000,
        createdAt=1,
    )


def _record(run_id: str = "run", **overrides: Any) -> dict[str, Any]:
    record: dict[str, Any] = {
        "version": 1,
        "id": run_id,
        "phase": "declared",
        "originalFailure": {"value": {}},
        "actions": [],
        "interventions": [],
        "intentDigest": "digest",
        "createdAt": 1,
        "updatedAt": 1,
        "rootState": "pending",
    }
    record.update(overrides)
    return record


def _response(
    envelope: Envelope,
    *,
    record: dict[str, Any] | None = None,
    promise: DurablePromise | None = None,
    created: bool | None = None,
) -> ResponseEnvelope:
    data: dict[str, Any] = {
        "compensation": record if record is not None else _record(envelope.data["id"]),
        "promise": (
            promise if promise is not None else _promise(envelope.data["id"])
        ).model_dump(by_alias=True, exclude_none=True),
    }
    if created is not None:
        data["created"] = created
    return ResponseEnvelope(
        kind=envelope.kind,
        head=ResponseHead(corrId="corr", status=200, version=VERSION),
        data=data,
    )


class RecordingNetwork(Network):
    def __init__(self, handler: Any) -> None:
        self._handler = handler
        self.sent: list[Envelope] = []

    async def send(self, envelope: Envelope) -> ResponseEnvelope:
        self.sent.append(envelope.model_copy(deep=True))
        return await self._handler(envelope)

    async def subscribe(self, subject: str, queue_group: str | None = None) -> Any:
        raise NotImplementedError

    async def close(self) -> None:
        return None


async def _seed_run(
    network: LocalNetwork, run_id: str, *, timeout_at: int | None = None
) -> None:
    response = await network.send(
        _envelope(
            "promise.create",
            {
                "id": run_id,
                "timeoutAt": timeout_at
                if timeout_at is not None
                else 10_000_000_000_000,
                "param": JsonCodec()
                .encode({"func": "workflow", "args": [], "kwargs": {}})
                .model_dump(by_alias=True, exclude_none=True),
                "tags": {
                    "workflow:fn": "workflow",
                    "workflow:target": "nats://workers",
                },
            },
        )
    )
    assert response.head.status == 200


async def _acquire(network: LocalNetwork, run_id: str, pid: str = "worker-a") -> int:
    response = await network.send(
        _envelope(
            "task.acquire",
            {"id": run_id, "version": 0, "pid": pid, "ttl": RUN_TIMEOUT_MS},
        )
    )
    return int(response.data["task"]["version"])


async def _error(call: Any) -> tuple[int, Any]:
    try:
        await call
    except ServerError as exc:
        return exc.status, exc.data
    raise AssertionError("expected ServerError")


def _protection(origin: str = "orders") -> PayloadProtection:
    return PayloadProtection(
        {
            origin: {
                "current": "k2",
                "keys": {
                    "k1": KeyEntry(bytes([1]) * 32, bytes([2]) * 32, read_only=True),
                    "k2": KeyEntry(bytes([3]) * 32, bytes([4]) * 32),
                },
            }
        }
    )


def test_action_and_child_identities_are_stable_and_scoped() -> None:
    first = comp.compensation_action_id("run-1", "run-1/0", "release")
    assert first == comp.compensation_action_id("run-1", "run-1/0", "release")
    assert first != comp.compensation_action_id("run-1", "run-1/0", "refund")
    assert first != comp.compensation_action_id("run-1", "run-1/1", "release")
    assert first != comp.compensation_action_id("run-2", "run-1/0", "release")
    child = comp.compensation_child_id("run-1", first)
    assert child == comp.compensation_child_id("run-1", first)
    assert child.startswith("run-1/compensation/")
    assert len(child.rsplit("/", 1)[1]) == 64


def test_plan_resolves_reverse_order_groups_and_limits() -> None:
    plan = (
        comp.CompensationPlan.empty()
        .add("refund", "run/0", lambda ctx: None)
        .parallel(
            "cleanup",
            [
                comp.CompensationActionDefinition(
                    action_key="release", target_child_id="run/1", run=lambda ctx: None
                ),
                comp.CompensationActionDefinition(
                    action_key="notify", target_child_id="run/2", run=lambda ctx: None
                ),
            ],
        )
    )
    resolved = plan.resolve("run")
    assert [action.action_key for action in resolved] == ["refund", "release", "notify"]
    assert [action.group for action in resolved] == [None, "cleanup", "cleanup"]
    assert len({action.action_id for action in resolved}) == 3

    with pytest.raises(ValueError):
        comp.validate_compensation_action_input(
            comp.CompensationActionInput(action_id="a" * 257, target_child_id="run/0")
        )
    with pytest.raises(ValueError):
        comp.validate_compensation_action_input(
            comp.CompensationActionInput(action_id="ok", target_child_id="t" * 513)
        )
    with pytest.raises(ValueError):
        comp.validate_compensation_action_input(
            comp.CompensationActionInput(
                action_id="ok", target_child_id="run/0", group="g" * 129
            )
        )
    with pytest.raises(ValueError):
        comp.validate_compensation_action_input(
            comp.CompensationActionInput(
                action_id="ok", target_child_id="run/0", order=-1
            )
        )
    with pytest.raises(ValueError):
        comp.validate_compensation_action_input(
            comp.CompensationActionInput(action_id="bad\x00id", target_child_id="run/0")
        )
    with pytest.raises(ValueError):
        comp.validate_compensation_actions(
            [
                comp.CompensationActionInput(action_id=f"a{i}", target_child_id="run/0")
                for i in range(257)
            ]
        )


async def test_capability_gate_accepts_local_and_rejects_missing() -> None:
    await comp.require_compensation_capability(LocalNetwork())
    with pytest.raises(EngineIncompatibleError):
        await comp.require_compensation_capability(_NoCompensationNetwork())
    await comp.require_compensation_capability(
        object(), capabilities=frozenset({comp.COMPENSATION_CAPABILITY})
    )


class _NoCompensationNetwork:
    def supports(self, operation: str) -> bool:
        return False


def test_unknown_value_helpers_round_trip() -> None:
    value = comp.compensation_unknown_value("provider outcome unknown")
    assert comp.is_compensation_unknown_value(value)
    assert comp.compensation_unknown_evidence(value) == "provider outcome unknown"
    assert comp.compensation_unknown_value() == Value(
        headers={comp.COMPENSATION_UNKNOWN_HEADER: "unknown"}
    )
    assert comp.compensation_unknown_evidence(Value()) is None


def test_compensation_error_mapping_nats_and_connect() -> None:
    record = _record()
    mapped = comp.compensation_error_from_reply(
        409,
        "compensation.resolve",
        {"code": "resolution_conflict", "compensation": record},
    )
    assert isinstance(mapped, ResolutionConflictError)
    assert isinstance(mapped.record, comp.CompensationRecord)
    assert mapped.record.id == "run"

    connect = comp.compensation_error_from_reply(
        400,
        "compensation.begin",
        "compensation.begin failed: invalid_compensation_plan: duplicate action",
    )
    assert isinstance(connect, InvalidCompensationPlanError)

    opened = comp.compensation_error_from_reply(
        409, "task.fulfill", {"code": "compensation_open", "compensation": record}
    )
    assert isinstance(opened, CompensationOpenError)

    assert (
        comp.compensation_error_from_reply(404, "promise.get", {"code": "not_found"})
        is None
    )
    assert (
        comp.compensation_error_from_reply(400, "promise.create", {"code": "other"})
        is None
    )


def test_compensation_error_classes_have_codes() -> None:
    expected = {
        CompensationNotFoundError: "not_found",
        CompensationActionNotFoundError: "compensation_action_not_found",
        UnsupportedCompensationVersionError: "unsupported_compensation_version",
        CompensationPlanConflictError: "compensation_plan_conflict",
        InvalidCompensationPlanError: "invalid_compensation_plan",
        CompensationActionOutcomeConflictError: "compensation_action_outcome_conflict",
        CompensationOpenError: "compensation_open",
        CompensationClosedError: "compensation_closed",
        CompensationInterventionConflictError: "intervention_conflict",
        ResolutionConflictError: "resolution_conflict",
        InvalidResolutionError: "invalid_resolution",
        CompensationRunNotPendingError: "run_not_pending",
        CompensationNotAcquiredError: "not_acquired",
        CompensationLeaseHolderMismatchError: "lease_holder_mismatch",
    }
    for cls, code in expected.items():
        assert cls.code == code
        assert issubclass(cls, CompensationError)


async def test_namespace_begin_encoding_and_created() -> None:
    async def handler(envelope: Envelope) -> ResponseEnvelope:
        return _response(envelope, created=True)

    network = RecordingNetwork(handler)
    result = await comp.Compensations(network).begin(
        "run-1",
        pid="worker-a",
        version=3,
        original_failure=comp.CompensationFailureInput(
            child_id="run-1/1", value=Value(data="YmlsbGluZw==")
        ),
        actions=[
            comp.CompensationActionInput(
                action_id="release", target_child_id="run-1/0", order=1, group="cleanup"
            )
        ],
    )
    assert network.sent[0].kind == "compensation.begin"
    assert network.sent[0].data == {
        "id": "run-1",
        "pid": "worker-a",
        "version": 3,
        "recordVersion": 1,
        "originalFailure": {
            "childId": "run-1/1",
            "value": {"data": "YmlsbGluZw=="},
        },
        "actions": [
            {
                "actionId": "release",
                "targetChildId": "run-1/0",
                "order": 1,
                "group": "cleanup",
            }
        ],
    }
    assert result.created is True
    assert result.record.id == "run-1"


async def test_namespace_report_and_resolve_validation() -> None:
    async def handler(envelope: Envelope) -> ResponseEnvelope:
        return _response(envelope)

    network = RecordingNetwork(handler)
    namespace = comp.Compensations(network)
    await namespace.report_action(
        "run",
        pid="worker-a",
        version=1,
        action_id="release",
        outcome="unknown",
        evidence="provider timed out",
        allowed_resolutions=["mark_completed", "mark_failed"],
    )
    assert network.sent[0].kind == "compensation.action_report"
    assert network.sent[0].data["outcome"] == "unknown"
    assert network.sent[0].data["evidence"] == "provider timed out"

    with pytest.raises(ValueError):
        await namespace.report_action(
            "run",
            pid="worker-a",
            version=1,
            action_id="release",
            evidence="x" * 2049,
        )
    with pytest.raises(ValueError):
        await namespace.report_action(
            "run",
            pid="worker-a",
            version=1,
            action_id="release",
            allowed_resolutions=["mark_completed"] * 17,
        )
    with pytest.raises(ValueError):
        await namespace.report_action(
            "run",
            pid="worker-a",
            version=1,
            action_id="release",
            external_wait_id="w" * 513,
        )
    with pytest.raises(ValueError):
        await namespace.report_action(
            "run",
            pid="worker-a",
            version=1,
            action_id="release",
            wait_reason="r" * 1025,
        )
    with pytest.raises(ValueError):
        await namespace.report_action(
            "run",
            pid="worker-a",
            version=1,
            action_id="release",
            allowed_resolutions=["r" * 65],
        )
    with pytest.raises(ValueError):
        await namespace.resolve(
            "run",
            action_id="release",
            resolution="r" * 65,
        )
    with pytest.raises(ValueError):
        await namespace.resolve(
            "run",
            action_id="release",
            resolution="mark_completed",
            action_outcome="unknown",
        )


async def test_protected_namespace_seals_failures_and_allows_operator_metadata() -> (
    None
):
    secret = "CLEAR-FAILURE-SECRET"

    async def handler(envelope: Envelope) -> ResponseEnvelope:
        record = _record(envelope.data["id"])
        if envelope.kind == "compensation.resolve":
            record["intervention"] = {
                "actionId": "release",
                "failure": {"value": {}},
                "allowedResolutions": ["mark_failed"],
                "status": "open",
                "openedAt": 1,
                "intentDigest": "intent",
            }
        return _response(envelope, record=record)

    network = RecordingNetwork(handler)
    codec = ProtectedCodec("orders", _protection())
    namespace = comp.Compensations(network, codec)
    raw = Value(data=CODEC.encode(secret).data)

    await namespace.begin(
        "run",
        pid="worker-a",
        version=1,
        original_failure=comp.CompensationFailureInput(value=raw),
        actions=[
            comp.CompensationActionInput(action_id="release", target_child_id="run/0")
        ],
    )
    await namespace.report_action(
        "run",
        pid="worker-a",
        version=1,
        action_id="release",
        outcome="failed",
        failure=comp.CompensationFailureInput(child_id="run/0", value=raw),
        evidence="provider failure observed",
    )
    await namespace.open_intervention(
        "run",
        pid="worker-a",
        version=1,
        action_id="release",
        failure=comp.CompensationFailureInput(value=raw),
        evidence="operator intervention",
    )
    resolved = await namespace.resolve(
        "run",
        action_id="release",
        resolution="mark_failed",
        evidence="operator resolution",
        action_outcome="failed",
    )
    await namespace.get("run")

    assert [envelope.kind for envelope in network.sent] == [
        "compensation.begin",
        "compensation.action_report",
        "compensation.intervention_open",
        "compensation.resolve",
        "compensation.get",
    ]
    assert resolved.intervention.resolution_evidence is None

    sealed_begin = network.sent[0].data["originalFailure"]["value"]
    assert sealed_begin["headers"] == {
        "durable-nats:key-alias": "k2",
        "workflow:error": "application",
    }
    assert secret not in json.dumps(network.sent[0].data)
    assert (
        codec.decode(
            Value.model_validate(sealed_begin),
            promise_id="run",
            field="value",
            outcome="rejected",
        )["message"]
        == secret
    )

    sealed_report = network.sent[1].data["failure"]["value"]
    assert secret not in json.dumps(network.sent[1].data)
    assert (
        codec.decode(
            Value.model_validate(sealed_report),
            promise_id="run/0",
            field="value",
            outcome="rejected",
        )["message"]
        == secret
    )
    assert network.sent[1].data["evidence"] == "provider failure observed"

    sealed_intervention = network.sent[2].data["failure"]["value"]
    assert secret not in json.dumps(network.sent[2].data)
    assert (
        codec.decode(
            Value.model_validate(sealed_intervention),
            promise_id="run",
            field="value",
            outcome="rejected",
        )["message"]
        == secret
    )
    assert network.sent[2].data["evidence"] == "operator intervention"

    assert network.sent[3].data["evidence"] == "operator resolution"
    assert network.sent[3].data["actionOutcome"] == "failed"


async def test_local_begin_retry_and_plan_conflict() -> None:
    network = LocalNetwork()
    await _seed_run(network, "run")
    version = await _acquire(network, "run")
    namespace = comp.Compensations(network)
    actions = [
        comp.CompensationActionInput(action_id="release", target_child_id="run/0")
    ]

    first = await namespace.begin(
        "run",
        pid="worker-a",
        version=version,
        original_failure=comp.CompensationFailureInput(
            value=Value(data="YmlsbGluZw==")
        ),
        actions=actions,
    )
    assert first.created is True
    assert first.record.phase == "declared"
    assert first.record.actions[0].state == "not_started"
    assert first.record.actions[0].compensation_child_id.startswith("run/compensation/")

    retry = await namespace.begin(
        "run",
        pid="worker-a",
        version=version,
        original_failure=comp.CompensationFailureInput(
            value=Value(data="YmlsbGluZw==")
        ),
        actions=actions,
    )
    assert retry.created is False

    status, data = await _error(
        namespace.begin(
            "run",
            pid="worker-a",
            version=version,
            original_failure=comp.CompensationFailureInput(
                value=Value(data="YmlsbGluZw==")
            ),
            actions=[
                comp.CompensationActionInput(
                    action_id="refund", target_child_id="run/1"
                )
            ],
        )
    )
    assert status == 409
    assert data["code"] == "compensation_plan_conflict"


async def test_local_duplicate_action_is_invalid_plan() -> None:
    network = LocalNetwork()
    await _seed_run(network, "run")
    version = await _acquire(network, "run")
    status, data = await _error(
        comp.Compensations(network).begin(
            "run",
            pid="worker-a",
            version=version,
            original_failure=comp.CompensationFailureInput(value=Value()),
            actions=[
                comp.CompensationActionInput(action_id="same", target_child_id="run/0"),
                comp.CompensationActionInput(action_id="same", target_child_id="run/1"),
            ],
        )
    )
    assert status == 400
    assert data["code"] == "invalid_compensation_plan"


async def test_local_action_completion_settles_root_once() -> None:
    network = LocalNetwork()
    await _seed_run(network, "run")
    version = await _acquire(network, "run")
    namespace = comp.Compensations(network)
    begun = await namespace.begin(
        "run",
        pid="worker-a",
        version=version,
        original_failure=comp.CompensationFailureInput(
            child_id="run/charge", value=Value(data="YmlsbGluZw==")
        ),
        actions=[
            comp.CompensationActionInput(action_id="release", target_child_id="run/0")
        ],
    )
    action_id = begun.record.actions[0].action_id

    status, data = await _error(
        network.send(
            _envelope(
                "task.fulfill",
                {
                    "id": "run",
                    "version": version,
                    "action": {
                        "kind": "promise.settle",
                        "head": {"corrId": "f", "version": VERSION},
                        "data": {"id": "run", "state": "rejected", "value": {}},
                    },
                },
            )
        )
    )
    assert status == 409
    assert data["code"] == "compensation_open"

    completed = await namespace.report_action(
        "run",
        pid="worker-a",
        version=version,
        action_id=action_id,
        outcome="completed",
        evidence="provider release confirmed",
    )
    assert completed.record.phase == "completed"
    assert completed.record.outcome == "completed"
    assert completed.record.root_state == "rejected"
    assert completed.promise.state == "rejected"
    assert completed.promise.value.data == "YmlsbGluZw=="

    replay = await namespace.report_action(
        "run",
        pid="worker-a",
        version=version,
        action_id=action_id,
        outcome="completed",
    )
    assert len(replay.record.actions[0].reports) == 1


async def test_local_action_conflicts_and_lease_versions() -> None:
    network = LocalNetwork()
    await _seed_run(network, "run")
    version = await _acquire(network, "run")
    namespace = comp.Compensations(network)
    await namespace.begin(
        "run",
        pid="worker-a",
        version=version,
        original_failure=comp.CompensationFailureInput(value=Value()),
        actions=[
            comp.CompensationActionInput(action_id="refund", target_child_id="run/0"),
            comp.CompensationActionInput(action_id="release", target_child_id="run/1"),
        ],
    )
    await namespace.report_action(
        "run", pid="worker-a", version=version, action_id="refund", outcome="completed"
    )
    await network.send(_envelope("task.release", {"id": "run", "version": version}))
    response = await network.send(
        _envelope(
            "task.acquire",
            {"id": "run", "version": version, "pid": "worker-b", "ttl": RUN_TIMEOUT_MS},
        )
    )
    new_version = int(response.data["task"]["version"])

    replay = await namespace.report_action(
        "run",
        pid="worker-b",
        version=new_version,
        action_id="refund",
        outcome="completed",
    )
    assert len(replay.record.actions[0].reports) == 1

    status, data = await _error(
        namespace.report_action(
            "run",
            pid="worker-b",
            version=new_version,
            action_id="refund",
            outcome="failed",
        )
    )
    assert status == 409
    assert data["code"] == "compensation_action_outcome_conflict"

    status, data = await _error(
        namespace.report_action(
            "run",
            pid="worker-a",
            version=version,
            action_id="release",
            outcome="completed",
        )
    )
    assert status == 409
    assert data["code"] == "lease_holder_mismatch"


async def test_local_unknown_outcome_resolution_and_replay() -> None:
    network = LocalNetwork()
    await _seed_run(network, "run")
    version = await _acquire(network, "run")
    namespace = comp.Compensations(network)
    await namespace.begin(
        "run",
        pid="worker-a",
        version=version,
        original_failure=comp.CompensationFailureInput(value=Value()),
        actions=[
            comp.CompensationActionInput(action_id="release", target_child_id="run/0")
        ],
    )
    unknown = await namespace.report_action(
        "run",
        pid="worker-a",
        version=version,
        action_id="release",
        outcome="unknown",
        evidence="worker stopped after provider call",
        allowed_resolutions=["mark_completed", "mark_failed"],
    )
    assert unknown.record.phase == "needs_intervention"
    assert unknown.record.outcome is None
    assert unknown.promise.state == "pending"

    resolved = await namespace.resolve(
        "run",
        action_id="release",
        resolution="mark_completed",
        action_outcome="completed",
    )
    assert resolved.record.outcome == "completed"
    assert resolved.record.phase == "completed"
    assert resolved.action_outcome == "completed"
    assert resolved.promise.state == "rejected"

    replay = await namespace.resolve(
        "run",
        action_id="release",
        resolution="mark_completed",
        action_outcome="completed",
    )
    assert replay.record == resolved.record

    status, data = await _error(
        namespace.resolve(
            "run",
            action_id="release",
            resolution="mark_failed",
            action_outcome="failed",
        )
    )
    assert status == 409
    assert data["code"] == "compensation_closed"


async def test_local_terminal_acknowledgment_and_allowed_list_bypass() -> None:
    network = LocalNetwork()
    await _seed_run(network, "run")
    version = await _acquire(network, "run")
    namespace = comp.Compensations(network)
    await namespace.begin(
        "run",
        pid="worker-a",
        version=version,
        original_failure=comp.CompensationFailureInput(value=Value()),
        actions=[
            comp.CompensationActionInput(action_id="release", target_child_id="run/0")
        ],
    )
    failed = await namespace.report_action(
        "run",
        pid="worker-a",
        version=version,
        action_id="release",
        outcome="failed",
        failure=comp.CompensationFailureInput(value=Value(data="cmVsZWFzZQ==")),
        allowed_resolutions=["mark_completed"],
    )
    assert failed.record.outcome == "compensation_failed"
    assert failed.record.intervention is not None
    assert failed.record.intervention.status == "open"

    status, data = await _error(
        namespace.resolve("run", action_id="release", resolution="retry")
    )
    assert status == 409
    assert data["code"] == "compensation_closed"

    status, data = await _error(
        namespace.resolve("run", action_id="release", resolution="mark_completed")
    )
    assert status == 409
    assert data["code"] == "resolution_conflict"

    acknowledged = await namespace.resolve(
        "run", action_id="release", resolution="mark_failed"
    )
    assert acknowledged.record.outcome == "compensation_failed"
    assert acknowledged.record.intervention is not None
    assert acknowledged.record.intervention.status == "resolved"
    assert acknowledged.record.intervention.resolution == "mark_failed"

    inspected = await network.send(_envelope("run.inspect", {"id": "run"}))
    assert inspected.data["reason"]["kind"] == "terminal"


async def test_local_terminal_unknown_action_acknowledgment_requires_outcome() -> None:
    network = LocalNetwork()
    await _seed_run(network, "run")
    version = await _acquire(network, "run")
    namespace = comp.Compensations(network)
    await namespace.begin(
        "run",
        pid="worker-a",
        version=version,
        original_failure=comp.CompensationFailureInput(value=Value()),
        actions=[
            comp.CompensationActionInput(action_id="refund", target_child_id="run/0"),
            comp.CompensationActionInput(action_id="release", target_child_id="run/1"),
        ],
    )
    await namespace.report_action(
        "run",
        pid="worker-a",
        version=version,
        action_id="refund",
        outcome="unknown",
        allowed_resolutions=["retry"],
    )
    failed = await namespace.report_action(
        "run",
        pid="worker-a",
        version=version,
        action_id="release",
        outcome="failed",
        failure=comp.CompensationFailureInput(value=Value()),
    )
    assert failed.record.outcome == "compensation_failed"
    assert failed.record.intervention is not None
    assert failed.record.intervention.action_id == "refund"

    status, data = await _error(
        namespace.resolve("run", action_id="refund", resolution="mark_completed")
    )
    assert status == 409
    assert data["code"] == "compensation_closed"

    resolved = await namespace.resolve(
        "run",
        action_id="refund",
        resolution="mark_completed",
        action_outcome="completed",
    )
    assert resolved.record.outcome == "compensation_failed"
    assert resolved.record.actions[0].outcome == "completed"
    assert resolved.record.actions[1].outcome == "failed"
    assert resolved.record.blocking_action_id == "release"


async def test_local_wait_and_inspection_reason() -> None:
    network = LocalNetwork()
    await _seed_run(network, "run")
    version = await _acquire(network, "run")
    namespace = comp.Compensations(network)
    await namespace.begin(
        "run",
        pid="worker-a",
        version=version,
        original_failure=comp.CompensationFailureInput(value=Value()),
        actions=[
            comp.CompensationActionInput(action_id="release", target_child_id="run/0")
        ],
    )
    waiting = await namespace.report_action(
        "run",
        pid="worker-a",
        version=version,
        action_id="release",
        external_wait_id="approval-7",
        wait_reason="manual release",
    )
    assert waiting.record.phase == "waiting"
    assert waiting.record.external_wait_id == "approval-7"
    assert waiting.record.actions[0].external_wait_id == "approval-7"
    inspected = await network.send(_envelope("run.inspect", {"id": "run"}))
    assert inspected.data["reason"]["kind"] == "approval"
    assert inspected.data["reason"]["waitId"] == "approval-7"
    assert inspected.data["compensation"]["phase"] == "waiting"

    status, data = await _error(
        network.send(
            _envelope(
                "promise.settle",
                {"id": "run", "state": "rejected", "value": {}},
            )
        )
    )
    assert status == 409
    assert data["code"] == "compensation_open"


async def test_local_intervention_open_is_idempotent_by_intent() -> None:
    network = LocalNetwork()
    await _seed_run(network, "run")
    version = await _acquire(network, "run")
    namespace = comp.Compensations(network)
    await namespace.begin(
        "run",
        pid="worker-a",
        version=version,
        original_failure=comp.CompensationFailureInput(value=Value()),
        actions=[
            comp.CompensationActionInput(action_id="release", target_child_id="run/0")
        ],
    )
    options = {
        "pid": "worker-a",
        "version": version,
        "action_id": "release",
        "failure": comp.CompensationFailureInput(value=Value(data="b3BlcmF0b3I=")),
        "allowed_resolutions": ["mark_completed", "mark_failed"],
    }
    first = await namespace.open_intervention("run", **options)
    assert first.record.intervention is not None
    assert first.record.intervention.status == "open"
    retry = await namespace.open_intervention("run", **options)
    assert retry.record.intervention == first.record.intervention

    status, data = await _error(
        namespace.open_intervention(
            "run",
            **{**options, "evidence": "different evidence"},
        )
    )
    assert status == 409
    assert data["code"] == "intervention_conflict"


async def test_compensation_records_do_not_expose_decoded_values() -> None:
    secret = "protected-secret"
    codec = ProtectedCodec("orders", _protection())
    sealed = codec.encode(
        {"name": "RuntimeError", "message": secret},
        promise_id="run",
        field="value",
        headers={"workflow:error": "application"},
        outcome="rejected",
    )
    record = comp.CompensationRecord.model_validate(
        _record(
            originalFailure={"value": sealed.model_dump(by_alias=True)},
            actions=[
                {
                    "actionId": "release",
                    "targetChildId": "run/0",
                    "compensationChildId": "run/compensation/abc",
                    "declarationIndex": 0,
                    "order": 0,
                    "state": "failed",
                    "outcome": "failed",
                    "failure": {"value": sealed.model_dump(by_alias=True)},
                    "started": True,
                    "reports": [],
                }
            ],
        )
    )
    rendered = repr(record)
    assert secret not in rendered
    assert secret not in str(record)
    assert sealed.data is not None
    assert secret not in sealed.data


# ---------------------------------------------------------------------------
# Worker integration
# ---------------------------------------------------------------------------


def _reserve(ctx: Context, seat: str) -> str:
    return seat


def _charge(ctx: Context) -> str:
    raise ValueError("billing failed")


def _release(ctx: Context) -> None:
    return None


def _workflow_with_plan(plan_factory: Any, charge_fn: Any = _charge) -> Any:
    def workflow(ctx: Context) -> Any:
        reserve_child = ctx.next_child_id()
        seat = yield ctx.step(_reserve, "12A")
        charge_child = ctx.next_child_id()
        try:
            yield ctx.step(charge_fn)
        except ValueError as failure:
            return (
                yield ctx.compensate(
                    plan_factory(ctx),
                    failure=failure,
                    failure_child_id=charge_child,
                )
            )
        return {"status": "booked", "seat": seat, "reserveChild": reserve_child}

    return workflow


def _register(worker: Worker, workflow: Any, **extra: Any) -> None:
    worker.register("workflow", workflow)
    worker.register("reserve", _reserve, retry=NeverRetry())
    worker.register("charge", _charge, retry=NeverRetry())
    for name, fn in extra.items():
        worker.register(name, fn, retry=NeverRetry())


async def _run_to_terminal(network: LocalNetwork, worker: Worker, run_id: str) -> None:
    await worker._execute_task(run_id, 0)


async def test_worker_compensates_in_reverse_declaration_order() -> None:
    network = LocalNetwork()
    calls: list[str] = []

    def first(ctx: Context) -> None:
        calls.append("first")

    def second(ctx: Context) -> None:
        calls.append("second")

    def workflow(ctx: Context) -> Any:
        yield ctx.step(_reserve, "12A")
        charge_child = ctx.next_child_id()
        try:
            yield ctx.step(_charge)
        except ValueError as failure:
            plan = (
                comp.CompensationPlan.empty()
                .add("first", "run/0", first)
                .add("second", "run/0", second)
            )
            return (
                yield ctx.compensate(
                    plan, failure=failure, failure_child_id=charge_child
                )
            )
        return None

    run_id = "compensation-order"
    await _seed_run(network, run_id)
    worker = Worker(network, "group", "worker-a")
    worker.register("workflow", workflow)
    worker.register("reserve", _reserve)
    worker.register("charge", _charge)
    worker.register("first", first)
    worker.register("second", second)

    await _run_to_terminal(network, worker, run_id)
    record = await comp.Compensations(network).get(run_id)
    assert record.record.outcome == "completed"
    assert [action.order for action in record.record.actions] == [1, 0]
    assert calls == ["second", "first"]


async def test_worker_parallel_group_runs_concurrently() -> None:
    network = LocalNetwork()
    calls: list[str] = []
    active = 0
    max_active = 0

    async def work(name: str) -> None:
        nonlocal active, max_active
        active += 1
        max_active = max(max_active, active)
        await asyncio.sleep(0.02)
        active -= 1
        calls.append(name)

    async def release(ctx: Context) -> None:
        await work("release")

    async def notify(ctx: Context) -> None:
        await work("notify")

    def workflow(ctx: Context) -> Any:
        yield ctx.step(_reserve, "12A")
        charge_child = ctx.next_child_id()
        try:
            yield ctx.step(_charge)
        except ValueError as failure:
            plan = comp.CompensationPlan.empty().parallel(
                "cleanup",
                [
                    comp.CompensationActionDefinition(
                        action_key="release", target_child_id="run/0", run=release
                    ),
                    comp.CompensationActionDefinition(
                        action_key="notify", target_child_id="run/0", run=notify
                    ),
                ],
            )
            return (
                yield ctx.compensate(
                    plan, failure=failure, failure_child_id=charge_child
                )
            )
        return None

    run_id = "compensation-parallel"
    await _seed_run(network, run_id)
    worker = Worker(network, "group", "worker-a")
    worker.register("workflow", workflow)
    worker.register("reserve", _reserve)
    worker.register("charge", _charge)

    await _run_to_terminal(network, worker, run_id)
    assert max_active == 2
    assert sorted(calls) == ["notify", "release"]


async def test_worker_replays_completed_action_after_crash() -> None:
    network = LocalNetwork()
    calls: list[str] = []

    def first(ctx: Context) -> None:
        calls.append("first")

    def second(ctx: Context) -> None:
        calls.append("second")

    def workflow(ctx: Context) -> Any:
        yield ctx.step(_reserve, "12A")
        charge_child = ctx.next_child_id()
        try:
            yield ctx.step(_charge)
        except ValueError as failure:
            plan = (
                comp.CompensationPlan.empty()
                .add("first", "run/0", first, order=0, evidence="first completed")
                .add("second", "run/0", second, order=1, evidence="second completed")
            )
            return (
                yield ctx.compensate(
                    plan, failure=failure, failure_child_id=charge_child
                )
            )
        return None

    run_id = "compensation-replay"
    await _seed_run(network, run_id)
    original_send = network.send
    armed = False

    async def crashing_send(envelope: Any) -> Any:
        nonlocal armed
        response = await original_send(envelope)
        if (
            envelope.kind == "compensation.action_report"
            and envelope.data.get("outcome") == "completed"
        ):
            armed = True
        if (
            armed
            and envelope.kind == "promise.create"
            and isinstance(envelope.data.get("id"), str)
            and "/compensation/" in envelope.data["id"]
        ):
            raise ConnectionError("simulated crash before the next action")
        return response

    network.send = crashing_send  # type: ignore[method-assign]
    worker = Worker(network, "group", "worker-a")
    worker.register("workflow", workflow)
    worker.register("reserve", _reserve)
    worker.register("charge", _charge)
    await worker._execute_task(run_id, 0)
    assert calls == ["first"]
    root = await network.send(_envelope("promise.get", {"id": run_id}))
    assert root.data["promise"]["state"] == "pending"

    network.send = original_send  # type: ignore[method-assign]
    replacement = Worker(network, "group", "worker-b")
    replacement.register("workflow", workflow)
    replacement.register("reserve", _reserve)
    replacement.register("charge", _charge)
    await replacement._execute_task(run_id, await _task_version(network, run_id))

    record = await comp.Compensations(network).get(run_id)
    assert record.record.outcome == "completed"
    assert [action.outcome for action in record.record.actions] == [
        "completed",
        "completed",
    ]
    assert calls == ["first", "second"]
    root = await network.send(_envelope("promise.get", {"id": run_id}))
    assert root.data["promise"]["state"] == "rejected"
    assert (
        CODEC.decode(Value.model_validate(root.data["promise"]["value"]))
        == "billing failed"
    )


async def test_worker_failed_action_opens_intervention_and_ack() -> None:
    network = LocalNetwork()

    def release(ctx: Context) -> None:
        raise ValueError("provider rejected release")

    def workflow(ctx: Context) -> Any:
        yield ctx.step(_reserve, "12A")
        charge_child = ctx.next_child_id()
        try:
            yield ctx.step(_charge)
        except ValueError as failure:
            plan = comp.CompensationPlan.empty().add(
                "release",
                "run/0",
                release,
                evidence="provider rejected release",
                allowed_resolutions=["mark_failed"],
            )
            return (
                yield ctx.compensate(
                    plan, failure=failure, failure_child_id=charge_child
                )
            )
        return None

    run_id = "compensation-failure"
    await _seed_run(network, run_id)
    worker = Worker(network, "group", "worker-a")
    worker.register("workflow", workflow)
    worker.register("reserve", _reserve)
    worker.register("charge", _charge)

    await _run_to_terminal(network, worker, run_id)
    result = await comp.Compensations(network).get(run_id)
    assert result.record.outcome == "compensation_failed"
    assert result.record.intervention is not None
    assert result.record.intervention.action_id == result.record.actions[0].action_id
    assert result.record.intervention.status == "open"

    inspected = await network.send(_envelope("run.inspect", {"id": run_id}))
    assert inspected.data["reason"]["kind"] == "needs_intervention"
    assert inspected.data["reason"]["childId"] == "run/0"
    assert inspected.data["reason"]["function"] == (
        result.record.actions[0].compensation_child_id
    )

    acknowledged = await comp.Compensations(network).resolve(
        run_id,
        action_id=result.record.actions[0].action_id,
        resolution="mark_failed",
        evidence="operator confirmed provider state",
    )
    assert acknowledged.record.intervention is not None
    assert acknowledged.record.intervention.status == "resolved"

    terminal = await network.send(_envelope("run.inspect", {"id": run_id}))
    assert terminal.data["reason"]["kind"] == "terminal"
    assert terminal.data["reason"]["childId"] == "run/0"
    with pytest.raises(CompensationClosedError):
        await comp.Compensations(network).resolve(
            run_id,
            action_id=result.record.actions[0].action_id,
            resolution="retry",
        )


async def test_worker_unknown_action_requires_operator_resolution() -> None:
    network = LocalNetwork()

    def release(ctx: Context) -> None:
        raise comp.CompensationActionUnknownError(
            "provider timed out", "provider outcome could not be read"
        )

    def workflow(ctx: Context) -> Any:
        yield ctx.step(_reserve, "12A")
        charge_child = ctx.next_child_id()
        try:
            yield ctx.step(_charge)
        except ValueError as failure:
            plan = comp.CompensationPlan.empty().add("release", "run/0", release)
            return (
                yield ctx.compensate(
                    plan, failure=failure, failure_child_id=charge_child
                )
            )
        return None

    run_id = "compensation-unknown"
    await _seed_run(network, run_id)
    worker = Worker(network, "group", "worker-a")
    worker.register("workflow", workflow)
    worker.register("reserve", _reserve)
    worker.register("charge", _charge)

    await _run_to_terminal(network, worker, run_id)
    current = await comp.Compensations(network).get(run_id)
    assert current.record.phase == "needs_intervention"
    assert current.record.outcome is None
    assert current.record.actions[0].outcome == "unknown"
    assert current.promise.state == "pending"

    client = Client(network, "group", "pid")
    with pytest.raises(CompensationOpenError):
        await client.promises.resolve(run_id, "late")

    resolved = await client.compensations.resolve(
        run_id,
        action_id=current.record.actions[0].action_id,
        resolution="mark_completed",
        action_outcome="completed",
    )
    assert resolved.record.outcome == "completed"
    assert resolved.action_outcome == "completed"
    assert resolved.promise.state == "rejected"


async def test_worker_requires_compensation_capability() -> None:
    class _NoCompNetwork(LocalNetwork):
        def supports(self, operation: str | Any) -> bool:
            return False

    network = _NoCompNetwork()
    network.capabilities = frozenset()
    run_id = "compensation-capability"
    await _seed_run(network, run_id)

    def release(ctx: Context) -> None:
        return None

    def workflow(ctx: Context) -> Any:
        yield ctx.step(_reserve, "12A")
        charge_child = ctx.next_child_id()
        try:
            yield ctx.step(_charge)
        except ValueError as failure:
            return (
                yield ctx.compensate(
                    comp.CompensationPlan.empty().add("release", "run/0", release),
                    failure=failure,
                    failure_child_id=charge_child,
                )
            )
        return None

    worker = Worker(network, "group", "worker-a")
    worker.register("workflow", workflow)
    worker.register("reserve", _reserve)
    worker.register("charge", _charge)
    await worker._execute_task(run_id, 0)
    with pytest.raises(CompensationNotFoundError):
        await comp.Compensations(network).get(run_id)
    root = await network.send(_envelope("promise.get", {"id": run_id}))
    assert root.data["promise"]["state"] == "rejected"


async def test_worker_action_retry_policy() -> None:
    network = LocalNetwork()
    attempts = 0

    def flaky(ctx: Context) -> None:
        nonlocal attempts
        attempts += 1
        if attempts < 2:
            raise ValueError("try again")

    def workflow(ctx: Context) -> Any:
        yield ctx.step(_reserve, "12A")
        charge_child = ctx.next_child_id()
        try:
            yield ctx.step(_charge)
        except ValueError as failure:
            plan = comp.CompensationPlan.empty().add(
                "flaky",
                "run/0",
                flaky,
                retry=ExponentialRetry(max_attempts=2, base_delay_ms=0, jitter=False),
            )
            return (
                yield ctx.compensate(
                    plan, failure=failure, failure_child_id=charge_child
                )
            )
        return None

    run_id = "compensation-retry"
    await _seed_run(network, run_id)
    worker = Worker(network, "group", "worker-a")
    worker.register("workflow", workflow)
    worker.register("reserve", _reserve)
    worker.register("charge", _charge)

    await _run_to_terminal(network, worker, run_id)
    assert attempts == 2
    record = await comp.Compensations(network).get(run_id)
    assert record.record.outcome == "completed"
    assert record.record.actions[0].outcome == "completed"


async def test_worker_does_not_fulfill_root_after_compensation_terminal() -> None:
    network = LocalNetwork()
    fulfill_calls: list[str] = []
    original_send = network.send

    async def recording_send(envelope: Any) -> Any:
        if envelope.kind == "task.fulfill":
            fulfill_calls.append(envelope.data.get("id", ""))
        return await original_send(envelope)

    network.send = recording_send  # type: ignore[method-assign]

    def release(ctx: Context) -> None:
        return None

    def workflow(ctx: Context) -> Any:
        yield ctx.step(_reserve, "12A")
        charge_child = ctx.next_child_id()
        try:
            yield ctx.step(_charge)
        except ValueError as failure:
            return (
                yield ctx.compensate(
                    comp.CompensationPlan.empty().add("release", "run/0", release),
                    failure=failure,
                    failure_child_id=charge_child,
                )
            )
        return None

    run_id = "compensation-no-fulfill"
    await _seed_run(network, run_id)
    worker = Worker(network, "group", "worker-a")
    worker.register("workflow", workflow)
    worker.register("reserve", _reserve)
    worker.register("charge", _charge)

    await worker._execute_task(run_id, 0)
    assert run_id not in fulfill_calls
    root = await network.send(_envelope("promise.get", {"id": run_id}))
    assert root.data["promise"]["state"] == "rejected"


def test_compensation_run_result_status_and_resolution_view() -> None:
    base = {
        "version": 1,
        "id": "run",
        "originalFailure": {"value": {}},
        "actions": [],
        "interventions": [],
        "intentDigest": "digest",
        "createdAt": 1,
        "updatedAt": 1,
        "rootState": "pending",
    }

    def result(record: dict[str, Any]) -> comp.CompensationRunResult:
        parsed = comp.CompensationRecord.model_validate(record)
        return comp.compensation_run_result(
            comp.CompensationResult(
                compensation=parsed, promise=_promise("run"), created=None
            )
        )

    assert result({**base, "phase": "declared"}).status == "open"
    assert result({**base, "phase": "waiting"}).status == "waiting"
    assert result(
        {**base, "phase": "interrupted", "outcome": "interrupted"}
    ).status == ("interrupted")
    assert result({**base, "phase": "completed", "outcome": "completed"}).status == (
        "completed"
    )
    failed = result(
        {
            **base,
            "phase": "compensation_failed",
            "outcome": "compensation_failed",
            "intervention": {
                "actionId": "release",
                "failure": {"value": {}},
                "allowedResolutions": ["mark_failed"],
                "status": "open",
                "openedAt": 1,
                "intentDigest": "i",
            },
        }
    )
    assert failed.status == "failed"
    assert failed.needs_intervention is not None
    resolved = result(
        {
            **base,
            "phase": "compensation_failed",
            "outcome": "compensation_failed",
            "intervention": {
                "actionId": "release",
                "failure": {"value": {}},
                "allowedResolutions": ["mark_failed"],
                "status": "resolved",
                "openedAt": 1,
                "resolution": "mark_failed",
                "resolvedAt": 2,
                "intentDigest": "i",
            },
        }
    )
    assert resolved.resolution is not None
    assert resolved.resolution.action_id == "release"
    assert resolved.resolution.resolution == "mark_failed"


def _unknown_release(ctx: Context) -> None:
    raise comp.CompensationActionUnknownError(
        "provider timed out", "provider outcome could not be read"
    )


def _open_compensation_worker(
    network: LocalNetwork,
    worker_id: str,
    workflow: Any,
    retry: Any = None,
    event_observer: Any = None,
) -> Worker:
    worker = Worker(network, "group", worker_id, event_observer=event_observer)
    worker.register(
        "workflow",
        workflow,
        idempotent=False,
        retry=retry if retry is not None else NeverRetry(),
    )
    worker.register("reserve", _reserve)
    worker.register("charge", _charge)
    return worker


async def _task_version(network: LocalNetwork, run_id: str) -> int:
    """Read the version a redelivery would carry, without recording the read."""
    task = await LocalNetwork.send(network, _envelope("task.get", {"id": run_id}))
    return task.data["task"]["version"]


async def _attempt(
    network: LocalNetwork,
    worker_id: str,
    workflow: Any,
    run_id: str,
    retry: Any = None,
) -> HandlerOutcome:
    """Run one attempt of the run and return how its handler finished."""
    events: list[Any] = []
    worker = _open_compensation_worker(
        network, worker_id, workflow, retry, events.append
    )
    worker._start_event_dispatcher()
    await worker._execute_task(run_id, await _task_version(network, run_id))
    await worker.stop()
    finished = [event for event in events if isinstance(event, HandlerFinished)]
    assert len(finished) == 1
    return finished[0].outcome


def _record_kinds(network: LocalNetwork) -> list[str]:
    kinds: list[str] = []
    original_send = network.send

    async def recording_send(envelope: Any) -> Any:
        kinds.append(envelope.kind)
        return await original_send(envelope)

    network.send = recording_send  # type: ignore[method-assign]
    return kinds


async def _recover_lease(network: LocalNetwork, run_id: str) -> None:
    """Release the held lease, as lease expiry does, without recording it."""
    task = await LocalNetwork.send(network, _envelope("task.get", {"id": run_id}))
    assert task.data["task"]["state"] == "acquired"
    released = await LocalNetwork.send(
        network,
        _envelope(
            "task.release",
            {"id": run_id, "version": task.data["task"]["version"]},
        ),
    )
    assert released.head.status == 200


async def _assert_open_compensation_stays_pending(
    network: LocalNetwork, run_id: str, marker_id: str | None = None
) -> None:
    if marker_id is not None:
        marker = await network.send(_envelope("promise.get", {"id": marker_id}))
        assert marker.data["promise"]["state"] == "resolved"
    current = await comp.Compensations(network).get(run_id)
    assert current.record.phase == "needs_intervention"
    assert current.record.outcome is None
    assert current.promise.state == "pending"


def _guide_workflow(ctx: Context) -> Any:
    yield ctx.step(_reserve, "12A")
    charge_child = ctx.next_child_id()
    try:
        yield ctx.step(_charge)
    except ValueError as failure:
        plan = comp.CompensationPlan.empty().add("release", "run/0", _unknown_release)
        result = yield ctx.compensate(
            plan, failure=failure, failure_child_id=charge_child
        )
        return {"status": "cancelled", "compensation": result.status}
    return None


async def test_worker_leaves_open_compensation_pending_after_a_returned_value() -> None:
    network = LocalNetwork()
    run_id = "compensation-open-return"
    await _seed_run(network, run_id)
    kinds = _record_kinds(network)

    assert (
        await _attempt(network, "worker-a", _guide_workflow, run_id)
        is HandlerOutcome.SUSPENDED
    )
    assert "task.fulfill" not in kinds
    await _assert_open_compensation_stays_pending(
        network, run_id, f"{run_id}/inflight/0"
    )

    await _recover_lease(network, run_id)
    kinds.clear()
    assert (
        await _attempt(network, "worker-b", _guide_workflow, run_id)
        is HandlerOutcome.SUSPENDED
    )
    assert "task.acquire" in kinds
    assert "task.fulfill" not in kinds
    await _assert_open_compensation_stays_pending(
        network, run_id, f"{run_id}/inflight/1"
    )


@pytest.mark.parametrize(
    "retry",
    [NeverRetry(), ExponentialRetry(max_attempts=3, base_delay_ms=0, jitter=False)],
    ids=["never", "exponential"],
)
async def test_worker_leaves_open_compensation_pending_after_a_raised_failure(
    retry: Any,
) -> None:
    network = LocalNetwork()

    def workflow(ctx: Context) -> Any:
        yield ctx.step(_reserve, "12A")
        charge_child = ctx.next_child_id()
        try:
            yield ctx.step(_charge)
        except ValueError as failure:
            plan = comp.CompensationPlan.empty().add(
                "release", "run/0", _unknown_release
            )
            yield ctx.compensate(plan, failure=failure, failure_child_id=charge_child)
            raise
        return None

    run_id = "compensation-open-raise"
    await _seed_run(network, run_id)
    kinds = _record_kinds(network)

    assert (
        await _attempt(network, "worker-a", workflow, run_id, retry)
        is HandlerOutcome.SUSPENDED
    )
    assert "task.fulfill" not in kinds
    assert "task.release" not in kinds
    await _assert_open_compensation_stays_pending(
        network, run_id, f"{run_id}/inflight/0"
    )

    await _recover_lease(network, run_id)
    kinds.clear()
    assert (
        await _attempt(network, "worker-b", workflow, run_id, retry)
        is HandlerOutcome.SUSPENDED
    )
    assert "task.acquire" in kinds
    assert "task.fulfill" not in kinds
    assert "task.release" not in kinds
    await _assert_open_compensation_stays_pending(
        network, run_id, f"{run_id}/inflight/1"
    )


@pytest.mark.parametrize("ending", ["return", "raise"])
async def test_worker_leaves_open_compensation_pending_when_patched_code_skips_it(
    ending: str,
) -> None:
    network = LocalNetwork()

    def patched(ctx: Context) -> Any:
        yield ctx.step(_reserve, "12A")
        try:
            yield ctx.step(_charge)
        except ValueError:
            if ending == "raise":
                raise
            return {"status": "cancelled"}
        return None

    run_id = f"compensation-open-patched-{ending}"
    await _seed_run(network, run_id)
    assert (
        await _attempt(network, "worker-a", _guide_workflow, run_id)
        is HandlerOutcome.SUSPENDED
    )
    await _assert_open_compensation_stays_pending(
        network, run_id, f"{run_id}/inflight/0"
    )

    await _recover_lease(network, run_id)
    kinds = _record_kinds(network)
    assert (
        await _attempt(network, "worker-b", patched, run_id) is HandlerOutcome.SUSPENDED
    )
    assert "task.fulfill" in kinds
    await _assert_open_compensation_stays_pending(
        network, run_id, f"{run_id}/inflight/1"
    )


@pytest.mark.parametrize(
    "plan_factory",
    [lambda ctx: comp.CompensationPlan.empty(), lambda ctx: []],
    ids=["builder", "list"],
)
async def test_compensate_refuses_an_empty_plan(plan_factory: Any) -> None:
    network = LocalNetwork()
    run_id = "compensation-empty"
    await _seed_run(network, run_id)
    worker = Worker(network, "group", "worker-a")
    worker.register("workflow", _workflow_with_plan(plan_factory), retry=NeverRetry())
    worker.register("reserve", _reserve, retry=NeverRetry())
    worker.register("charge", _charge, retry=NeverRetry())

    await worker._execute_task(run_id, 0)

    root = await network.send(_envelope("promise.get", {"id": run_id}))
    assert root.data["promise"]["state"] == "rejected"
    failure = CODEC.decode(Value.model_validate(root.data["promise"]["value"]))
    assert "at least one action" in str(failure)
    with pytest.raises(CompensationNotFoundError):
        await comp.Compensations(network).get(run_id)


async def test_replay_halts_at_an_undeclared_compensation() -> None:
    network = LocalNetwork()
    client = Client(network, "group", "pid")

    def workflow(ctx: Context) -> Any:
        return (
            yield ctx.compensate(
                comp.CompensationPlan.empty().add("release", "run/0", _unknown_release),
                failure="billing failed",
            )
        )

    run_id = "compensation-replay-frontier"
    await client.workflows.start(run_id, "workflow", [])

    report = await replay(network, {"workflow": workflow}, run_id)

    assert report.outcome == NewEffect(
        f"{run_id}/compensation", CallKind.COMPENSATION, None
    )
