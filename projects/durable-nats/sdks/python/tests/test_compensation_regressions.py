"""Regression tests for compensation, intervention, and cancellation behavior."""

from __future__ import annotations

import asyncio
from typing import Any

import pytest

import durable_nats_sdk.compensation as comp
from durable_nats_sdk.client import Client
from durable_nats_sdk.codec import JsonCodec
from durable_nats_sdk.context import Context
from durable_nats_sdk.durable import CoroutineEngine
from durable_nats_sdk.errors import (
    NondeterminismError,
    CompensationOpenError,
    CompensationPlanConflictError,
    PayloadTooLargeError,
)
from durable_nats_sdk.events import HandlerFinished, HandlerOutcome, ReplayTracker
from durable_nats_sdk.journal import ARGS_TAG, FN_TAG
from durable_nats_sdk.local_network import LocalNetwork, ManualClock
from durable_nats_sdk.network import Network, ServerError
from durable_nats_sdk.replay import replay
from durable_nats_sdk.report import Diverged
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


def _response(kind: str, status: int, data: dict[str, Any]) -> ResponseEnvelope:
    return ResponseEnvelope(
        kind=kind,
        head=ResponseHead(corrId="corr", status=status, version=VERSION),
        data=data,
    )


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
                "param": CODEC.encode(
                    {"func": "workflow", "args": [], "kwargs": {}}
                ).model_dump(by_alias=True, exclude_none=True),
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


def _reserve(ctx: Context, seat: str) -> str:
    return seat


def _charge(ctx: Context) -> str:
    raise ValueError("billing failed")


def _release(ctx: Context) -> None:
    return None


async def _run_to_terminal(network: LocalNetwork, worker: Worker, run_id: str) -> None:
    await worker._execute_task(run_id, 0)


def _action_child_id(run_id: str, target: str, action_key: str) -> str:
    action_id = comp.compensation_action_id(run_id, target, action_key)
    return comp.compensation_child_id(run_id, action_id)


async def test_workflow_allowlist_is_fallback_for_actions_without_override() -> None:
    ctx = Context("run")
    plan = comp.CompensationPlan.empty().add("release", "run/0", _release)
    effect = ctx.compensate(
        plan,
        failure="boom",
        allowed_resolutions=["mark_failed"],
    )
    assert effect.actions[0].allowed_resolutions == ("mark_failed",)


async def test_workflow_allowlist_is_validated_before_declaring_plan() -> None:
    ctx = Context("run")
    plan = comp.CompensationPlan.empty().add("release", "run/0", _release)
    with pytest.raises(ValueError):
        ctx.compensate(
            plan,
            failure="boom",
            allowed_resolutions=["x" * 65],
        )


async def test_namespace_refuses_empty_plan_before_network() -> None:
    network = _RecordingNetwork()
    namespace = comp.Compensations(network)
    with pytest.raises(ValueError):
        await namespace.begin(
            "run",
            pid="worker-a",
            version=1,
            original_failure=comp.CompensationFailureInput(value=Value()),
            actions=[],
        )
    assert network.sent == []


async def test_successful_reserve_child_is_not_used_as_original_failure() -> None:
    network = LocalNetwork()
    run_id = "compensation-original-failure"

    def workflow(ctx: Context) -> Any:
        yield ctx.step(_reserve, "12A")
        try:
            raise RuntimeError("own failure")
        except RuntimeError as failure:
            plan = comp.CompensationPlan.empty().add("release", "run/0", _release)
            return (yield ctx.compensate(plan, failure=failure))

    await _seed_run(network, run_id)
    worker = Worker(network, "group", "worker-a")
    worker.register("workflow", workflow, retry=NeverRetry())
    worker.register("reserve", _reserve, retry=NeverRetry())
    await _run_to_terminal(network, worker, run_id)

    root = await network.send(_envelope("promise.get", {"id": run_id}))
    assert root.data["promise"]["state"] == "rejected"
    value = CODEC.decode(Value.model_validate(root.data["promise"]["value"]))
    assert value == "own failure"


async def test_compensation_child_reuse_rejects_different_arguments() -> None:
    network = LocalNetwork()
    run_id = "compensation-fingerprint"
    calls: list[str] = []

    def undo(ctx: Context, seat: str) -> None:
        calls.append(seat)

    def workflow(ctx: Context) -> Any:
        plan = comp.CompensationPlan.empty().add(
            "undo", "run/0", undo, kwargs={"seat": "12B"}
        )
        return (yield ctx.compensate(plan, failure="boom"))

    child_id = _action_child_id(run_id, "run/0", "undo")
    await _seed_run(network, run_id)
    created = await network.send(
        _envelope(
            "promise.create",
            {
                "id": child_id,
                "timeoutAt": 10_000_000_000_000,
                "param": CODEC.encode(
                    {"func": "undo", "args": [], "kwargs": {"seat": "12A"}}
                ).model_dump(by_alias=True, exclude_none=True),
                "tags": {
                    FN_TAG: "undo",
                    ARGS_TAG: CODEC.fingerprint(
                        {"args": [], "kwargs": {"seat": "12A"}}
                    ),
                },
            },
        )
    )
    assert created.head.status == 200

    worker = Worker(network, "group", "worker-a")
    worker.register("workflow", workflow, retry=NeverRetry())
    worker.register("undo", undo, retry=NeverRetry())
    await _run_to_terminal(network, worker, run_id)

    assert calls == []


class _StaleCreateNetwork(LocalNetwork):
    def __init__(self, child_id: str, stale: dict[str, Any]) -> None:
        super().__init__()
        self._child_id = child_id
        self._stale = stale
        self._created = False

    async def send(self, envelope: Envelope) -> ResponseEnvelope:
        if (
            envelope.kind == "promise.get"
            and envelope.data.get("id") == self._child_id
            and not self._created
        ):
            raise ServerError(404, "promise.get", {"code": "not_found"})
        if (
            envelope.kind == "promise.create"
            and envelope.data.get("id") == self._child_id
        ):
            self._created = True
            return _response("promise.create", 200, {"promise": self._stale})
        return await super().send(envelope)


class _ResumeStatusNetwork(LocalNetwork):
    def __init__(self, wait_id: str, value: Value) -> None:
        super().__init__()
        self._wait_id = wait_id
        self._resume_value = value
        self.suspend_statuses: list[int] = []

    async def send(self, envelope: Envelope) -> ResponseEnvelope:
        if envelope.kind != "task.suspend":
            return await super().send(envelope)
        await super().send(
            _envelope(
                "promise.settle",
                {
                    "id": self._wait_id,
                    "state": "resolved",
                    "value": self._resume_value.model_dump(
                        by_alias=True, exclude_none=True
                    ),
                },
            )
        )
        task_id = envelope.data["id"]
        acquired = dict(self._tasks[task_id])
        response = await super().send(envelope)
        self._tasks[task_id] = acquired
        response.head.status = 300
        self.suspend_statuses.append(response.head.status)
        return response


async def _run_external_wait_compensation(
    network: LocalNetwork, run_id: str, *, idempotent: bool | None = None
) -> tuple[list[str], comp.CompensationResult]:
    calls: list[str] = []

    def wait_for_approval(ctx: Context) -> Any:
        calls.append("called")
        value = yield ctx.external("approval-7")
        return value

    def workflow(ctx: Context) -> Any:
        plan = comp.CompensationPlan.empty().add(
            "approval",
            "run/0",
            wait_for_approval,
            idempotent=idempotent,
        )
        return (yield ctx.compensate(plan, failure="boom"))

    await _seed_run(network, run_id)
    await network.send(
        _envelope(
            "promise.create",
            {
                "id": "approval-7",
                "timeoutAt": 10_000_000_000_000,
                "param": Value().model_dump(by_alias=True, exclude_none=True),
                "tags": {"workflow:external": "true"},
            },
        )
    )
    worker = Worker(network, "group", "worker-a")
    worker.register("workflow", workflow, retry=NeverRetry())
    worker.register("wait_for_approval", wait_for_approval, retry=NeverRetry())
    await _run_to_terminal(network, worker, run_id)
    return calls, await comp.Compensations(network).get(run_id)


async def test_idempotent_create_reuse_rejects_different_arguments() -> None:
    run_id = "compensation-fingerprint-create"
    child_id = _action_child_id(run_id, "run/0", "undo")
    stale = _promise(child_id).model_dump(by_alias=True, exclude_none=True)
    stale["tags"] = {
        FN_TAG: "undo",
        ARGS_TAG: CODEC.fingerprint({"args": [], "kwargs": {"seat": "12A"}}),
    }
    network = _StaleCreateNetwork(child_id, stale)
    calls: list[str] = []

    def undo(ctx: Context, seat: str) -> None:
        calls.append(seat)

    def workflow(ctx: Context) -> Any:
        plan = comp.CompensationPlan.empty().add(
            "undo", "run/0", undo, kwargs={"seat": "12B"}
        )
        return (yield ctx.compensate(plan, failure="boom"))

    await _seed_run(network, run_id)
    worker = Worker(network, "group", "worker-a")
    worker.register("workflow", workflow, retry=NeverRetry())
    worker.register("undo", undo, retry=NeverRetry())
    await _run_to_terminal(network, worker, run_id)

    assert calls == []


async def test_compensation_child_argument_mismatch_marks_replay_diverged() -> None:
    run_id = "compensation-fingerprint-diverged"
    child_id = _action_child_id(run_id, "run/0", "undo")
    recorded = _promise(child_id).model_dump(by_alias=True, exclude_none=True)
    recorded["tags"] = {
        FN_TAG: "undo",
        ARGS_TAG: CODEC.fingerprint({"args": [], "kwargs": {"seat": "12A"}}),
    }
    network = _StaleCreateNetwork(child_id, recorded)
    await _seed_run(network, run_id)
    tracker = ReplayTracker()

    def undo(ctx: Context, seat: str) -> None:
        return None

    def workflow(ctx: Context) -> Any:
        plan = comp.CompensationPlan.empty().add(
            "undo", "run/0", undo, kwargs={"seat": "12B"}
        )
        return (yield ctx.compensate(plan, failure="boom"))

    with pytest.raises(NondeterminismError):
        await CoroutineEngine(
            network=network,
            codec=CODEC,
            registry={"undo": undo},
            task_id=run_id,
            pid="worker-a",
            replay_tracker=tracker,
        ).run(workflow, (), {})

    assert not tracker.matched


async def test_success_evidence_receives_action_value() -> None:
    network = LocalNetwork()
    observed: list[Any] = []

    def release(ctx: Context) -> str:
        return "receipt-7"

    def evidence(observation: comp.CompensationActionObservation) -> str:
        observed.append(observation.value)
        return "recorded"

    def workflow(ctx: Context) -> Any:
        try:
            yield ctx.step(_charge)
        except ValueError as failure:
            plan = comp.CompensationPlan.empty().add(
                "release", "run/0", release, evidence=evidence
            )
            return (yield ctx.compensate(plan, failure=failure))
        return None

    run_id = "compensation-evidence-value"
    await _seed_run(network, run_id)
    worker = Worker(network, "group", "worker-a")
    worker.register("workflow", workflow, retry=NeverRetry())
    worker.register("charge", _charge, retry=NeverRetry())
    await _run_to_terminal(network, worker, run_id)

    assert observed == ["receipt-7"]


async def test_evidence_failure_does_not_rerun_settled_action() -> None:
    network = LocalNetwork()
    calls = 0

    def release(ctx: Context) -> str:
        nonlocal calls
        calls += 1
        return "receipt-7"

    def evidence(observation: comp.CompensationActionObservation) -> str:
        raise RuntimeError("evidence failed")

    def workflow(ctx: Context) -> Any:
        try:
            yield ctx.step(_charge)
        except ValueError as failure:
            plan = comp.CompensationPlan.empty().add(
                "release",
                "run/0",
                release,
                evidence=evidence,
                retry=ExponentialRetry(max_attempts=3, base_delay_ms=0, jitter=False),
            )
            return (yield ctx.compensate(plan, failure=failure))
        return None

    run_id = "compensation-evidence-retry"
    await _seed_run(network, run_id)
    worker = Worker(network, "group", "worker-a")
    worker.register("workflow", workflow, retry=NeverRetry())
    worker.register("charge", _charge, retry=NeverRetry())
    await _run_to_terminal(network, worker, run_id)

    assert calls == 1


async def test_versioned_non_idempotent_compensation_action_is_interrupted() -> None:
    network = LocalNetwork()
    run_id = "compensation-versioned-idem"
    calls: list[str] = []

    def undo(ctx: Context) -> None:
        calls.append("ran")

    def workflow(ctx: Context) -> Any:
        plan = comp.CompensationPlan.empty().add("undo", "run/0", undo)
        return (yield ctx.compensate(plan, failure="boom"))

    child_id = _action_child_id(run_id, "run/0", "undo")
    await _seed_run(network, run_id)
    created = await network.send(
        _envelope(
            "promise.create",
            {
                "id": child_id,
                "timeoutAt": 10_000_000_000_000,
                "param": CODEC.encode(
                    {"func": "undo", "args": [], "kwargs": {}}
                ).model_dump(by_alias=True, exclude_none=True),
                "tags": {
                    FN_TAG: "undo",
                    ARGS_TAG: CODEC.fingerprint({"args": [], "kwargs": {}}),
                },
            },
        )
    )
    assert created.head.status == 200

    worker = Worker(network, "group", "worker-a")
    worker.register("workflow", workflow, retry=NeverRetry())
    worker.register("undo", undo, version="v2", idempotent=False)
    await _run_to_terminal(network, worker, run_id)

    assert calls == []
    record = await comp.Compensations(network).get(run_id)
    assert record.record.actions[0].outcome == "unknown"


async def test_replay_reports_divergence_when_compensation_action_key_changes() -> None:
    network = LocalNetwork()

    def workflow(ctx: Context) -> Any:
        try:
            yield ctx.step(_charge)
        except ValueError as failure:
            plan = comp.CompensationPlan.empty().add("refund", "run/0", _release)
            return (yield ctx.compensate(plan, failure=failure))
        return None

    def patched(ctx: Context) -> Any:
        try:
            yield ctx.step(_charge)
        except ValueError as failure:
            plan = comp.CompensationPlan.empty().add("refund-v2", "run/0", _release)
            return (yield ctx.compensate(plan, failure=failure))
        return None

    run_id = "compensation-replay-intent"
    await _seed_run(network, run_id)
    worker = Worker(network, "group", "worker-a")
    worker.register("workflow", workflow, retry=NeverRetry())
    worker.register("charge", _charge, retry=NeverRetry())
    await _run_to_terminal(network, worker, run_id)

    report = await replay(
        network,
        {"workflow": patched, "charge": _charge},
        run_id,
    )
    assert isinstance(report.outcome, Diverged)


async def test_parallel_action_failure_cancels_and_joins_siblings() -> None:
    network = LocalNetwork()
    started = asyncio.Event()
    release = asyncio.Event()
    cancelled: list[bool] = []

    async def blocked(ctx: Context) -> None:
        started.set()
        try:
            await release.wait()
        except asyncio.CancelledError:
            cancelled.append(True)
            raise

    async def boom(ctx: Context) -> None:
        await started.wait()
        raise ConnectionError("infrastructure failure")

    def workflow(ctx: Context) -> Any:
        try:
            yield ctx.step(_charge)
        except ValueError as failure:
            plan = (
                comp.CompensationPlan.empty()
                .add("blocked", "run/0", blocked, group="g", order=0)
                .add("boom", "run/0", boom, group="g", order=1)
            )
            return (yield ctx.compensate(plan, failure=failure))
        return None

    run_id = "compensation-sibling-cancel"
    await _seed_run(network, run_id)
    worker = Worker(network, "group", "worker-a")
    worker.register("workflow", workflow, retry=NeverRetry())
    worker.register("charge", _charge, retry=NeverRetry())
    try:
        await _run_to_terminal(network, worker, run_id)
        await asyncio.sleep(0)
        assert cancelled == [True]
    finally:
        release.set()


async def test_compensation_waits_are_recorded_before_suspending_root() -> None:
    network = LocalNetwork()

    def wait_first(ctx: Context) -> Any:
        value = yield ctx.external("approval-7")
        return value

    def wait_second(ctx: Context) -> Any:
        value = yield ctx.external("approval-8")
        return value

    def workflow(ctx: Context) -> Any:
        try:
            yield ctx.step(_charge)
        except ValueError as failure:
            plan = (
                comp.CompensationPlan.empty()
                .add("first", "run/0", wait_first, group="g", order=0)
                .add("second", "run/0", wait_second, group="g", order=1)
            )
            return (yield ctx.compensate(plan, failure=failure))
        return None

    run_id = "compensation-wait-lease"
    await _seed_run(network, run_id)
    for wait_id in ("approval-7", "approval-8"):
        await network.send(
            _envelope(
                "promise.create",
                {
                    "id": wait_id,
                    "timeoutAt": 10_000_000_000_000,
                    "param": Value().model_dump(by_alias=True, exclude_none=True),
                    "tags": {"workflow:external": "true"},
                },
            )
        )
    worker = Worker(network, "group", "worker-a")
    worker.register("workflow", workflow, retry=NeverRetry())
    worker.register("charge", _charge, retry=NeverRetry())
    await _run_to_terminal(network, worker, run_id)

    record = await comp.Compensations(network).get(run_id)
    assert record.record.phase == "waiting"
    assert [action.external_wait_id for action in record.record.actions] == [
        "approval-7",
        "approval-8",
    ]
    task = await network.send(_envelope("task.get", {"id": run_id}))
    assert task.data["task"]["state"] == "suspended"


async def test_compensation_continues_same_attempt_when_suspend_reports_resume() -> (
    None
):
    network = _ResumeStatusNetwork("approval-7", CODEC.encode("approved"))
    run_id = "compensation-resume-300"

    calls, record = await _run_external_wait_compensation(network, run_id)

    assert network.suspend_statuses == [300]
    assert calls == ["called", "called"]
    assert record.record.outcome == "completed"
    assert [action.outcome for action in record.record.actions] == ["completed"]
    task = await network.send(_envelope("task.get", {"id": run_id}))
    assert task.data["task"]["state"] == "fulfilled"


async def test_non_idempotent_compensation_action_resumes_external_wait() -> None:
    network = _ResumeStatusNetwork("approval-7", CODEC.encode("approved"))
    run_id = "compensation-resume-non-idempotent"

    calls, record = await _run_external_wait_compensation(
        network, run_id, idempotent=False
    )

    assert network.suspend_statuses == [300]
    assert calls == ["called", "called"]
    assert record.record.outcome == "completed"
    assert [action.outcome for action in record.record.actions] == ["completed"]
    task = await network.send(_envelope("task.get", {"id": run_id}))
    assert task.data["task"]["state"] == "fulfilled"


async def test_open_intervention_blocks_completion_until_resolved() -> None:
    network = LocalNetwork()
    await _seed_run(network, "run")
    version = await _acquire(network, "run")
    namespace = comp.Compensations(network)
    begun = await namespace.begin(
        "run",
        pid="worker-a",
        version=version,
        original_failure=comp.CompensationFailureInput(value=Value()),
        actions=[
            comp.CompensationActionInput(action_id="release", target_child_id="run/0")
        ],
    )
    action_id = begun.record.actions[0].action_id
    await namespace.open_intervention(
        "run",
        pid="worker-a",
        version=version,
        action_id=action_id,
        failure=comp.CompensationFailureInput(value=Value()),
    )
    completed = await namespace.report_action(
        "run",
        pid="worker-a",
        version=version,
        action_id=action_id,
        outcome="completed",
    )
    assert completed.record.outcome is None
    assert completed.record.phase == "needs_intervention"
    assert completed.record.terminal_at is None
    assert completed.promise.state == "pending"

    resolved = await namespace.resolve(
        "run",
        action_id=action_id,
        resolution="mark_completed",
        action_outcome="completed",
    )
    assert resolved.record.outcome == "completed"
    assert resolved.record.terminal_at is not None


async def test_terminal_at_set_when_failure_follows_unknown() -> None:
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
            comp.CompensationActionInput(action_id="first", target_child_id="run/0"),
            comp.CompensationActionInput(action_id="second", target_child_id="run/1"),
        ],
    )
    await namespace.report_action(
        "run",
        pid="worker-a",
        version=version,
        action_id="first",
        outcome="unknown",
    )
    failed = await namespace.report_action(
        "run",
        pid="worker-a",
        version=version,
        action_id="second",
        outcome="failed",
        failure=comp.CompensationFailureInput(value=Value()),
    )
    assert failed.record.outcome == "compensation_failed"
    assert failed.record.terminal_at is not None


async def test_local_root_timeout_interrupts_compensation() -> None:
    clock = ManualClock(0)
    network = LocalNetwork(clock=clock)
    run_id = "compensation-timeout"
    await _seed_run(network, run_id, timeout_at=5_000)
    version = await _acquire(network, run_id)
    namespace = comp.Compensations(network)
    await namespace.begin(
        run_id,
        pid="worker-a",
        version=version,
        original_failure=comp.CompensationFailureInput(value=Value()),
        actions=[
            comp.CompensationActionInput(action_id="done", target_child_id="run/0"),
            comp.CompensationActionInput(action_id="waiting", target_child_id="run/1"),
        ],
    )
    await namespace.report_action(
        run_id,
        pid="worker-a",
        version=version,
        action_id="done",
        outcome="completed",
    )
    await namespace.report_action(
        run_id,
        pid="worker-a",
        version=version,
        action_id="waiting",
        external_wait_id="approval-7",
        wait_reason="waiting",
    )
    clock.advance_to_ms(5_001)
    await network.send(_envelope("compensation.get", {"id": run_id}))

    record = await comp.Compensations(network).get(run_id)
    assert record.record.phase == "interrupted"
    assert record.record.outcome == "interrupted"
    assert record.record.terminal_at == 5_000
    assert record.record.root_state == "rejected_timedout"
    states = {action.action_id: action.state for action in record.record.actions}
    assert states == {"done": "completed", "waiting": "unknown"}


@pytest.mark.parametrize("kind", ["compensation.get", "run.inspect"])
async def test_compensation_reads_commit_timeout_expiry_at_payload_limit(
    kind: str,
) -> None:
    clock = ManualClock(0)
    network = LocalNetwork(clock=clock)
    run_id = f"compensation-timeout-{kind}"
    await _seed_run(network, run_id, timeout_at=5_000)
    version = await _acquire(network, run_id)
    namespace = comp.Compensations(network)
    await namespace.begin(
        run_id,
        pid="worker-a",
        version=version,
        original_failure=comp.CompensationFailureInput(value=Value()),
        actions=[
            comp.CompensationActionInput(action_id="done", target_child_id="run/0"),
            comp.CompensationActionInput(action_id="waiting", target_child_id="run/1"),
        ],
    )
    await namespace.report_action(
        run_id,
        pid="worker-a",
        version=version,
        action_id="done",
        outcome="completed",
    )
    await namespace.report_action(
        run_id,
        pid="worker-a",
        version=version,
        action_id="waiting",
        external_wait_id="approval-7",
        wait_reason="waiting",
    )
    network._payload_limit = network._state_size()
    limit = network.payload_limit
    assert limit is not None
    clock.advance_to_ms(5_001)

    try:
        response = await network.send(_envelope(kind, {"id": run_id}))
    except PayloadTooLargeError as exc:
        pytest.fail(f"{kind} refused the expiry it triggered: {exc}")

    assert response.head.status == 200
    assert response.data["compensation"]["phase"] == "interrupted"
    assert response.data["compensation"]["outcome"] == "interrupted"
    assert network._state_size() > limit

    with pytest.raises(PayloadTooLargeError) as caught:
        await network.send(
            _envelope(
                "promise.create",
                {
                    "id": "oversized-write",
                    "timeoutAt": 10_000_000_000_000,
                    "param": CODEC.encode({"blob": "x" * 2_000}).model_dump(
                        by_alias=True, exclude_none=True
                    ),
                    "tags": {},
                },
            )
        )
    assert caught.value.operation == "promise.create"
    assert "oversized-write" not in network._promises


async def test_resolution_view_uses_recorded_action_outcome() -> None:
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
    await namespace.report_action(
        "run",
        pid="worker-a",
        version=version,
        action_id="release",
        outcome="unknown",
        allowed_resolutions=["mark_completed", "custom"],
    )
    authorized = await namespace.resolve(
        "run",
        action_id="release",
        resolution="mark_completed",
    )
    view = comp.compensation_run_result(authorized)
    assert view.resolution is not None
    assert view.resolution.action_outcome is None


async def test_resolution_view_reflects_explicit_outcome_for_custom_label() -> None:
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
    await namespace.report_action(
        "run",
        pid="worker-a",
        version=version,
        action_id="release",
        outcome="unknown",
        allowed_resolutions=["custom"],
    )
    resolved = await namespace.resolve(
        "run",
        action_id="release",
        resolution="custom",
        action_outcome="completed",
    )
    view = comp.compensation_run_result(resolved)
    assert view.resolution is not None
    assert view.resolution.action_outcome == "completed"


async def test_order_rejects_values_above_u32() -> None:
    with pytest.raises(ValueError):
        comp.validate_compensation_action_input(
            comp.CompensationActionInput(
                action_id="release",
                target_child_id="run/0",
                order=4_294_967_296,
            )
        )
    checked = comp.validate_compensation_action_input(
        comp.CompensationActionInput(
            action_id="release",
            target_child_id="run/0",
            order=4_294_967_295,
        )
    )
    assert checked.order == 4_294_967_295

    network = LocalNetwork()
    await _seed_run(network, "run")
    version = await _acquire(network, "run")
    status, _ = await _error(
        network.send(
            _envelope(
                "compensation.begin",
                {
                    "id": "run",
                    "pid": "worker-a",
                    "version": version,
                    "recordVersion": 1,
                    "originalFailure": {"value": {}},
                    "actions": [
                        {
                            "actionId": "release",
                            "targetChildId": "run/0",
                            "order": 4_294_967_296,
                        }
                    ],
                },
            )
        )
    )
    assert status == 400


async def test_compensation_child_uses_root_deadline() -> None:
    clock = ManualClock(0)
    network = LocalNetwork(clock=clock)

    def workflow(ctx: Context) -> Any:
        try:
            yield ctx.step(_charge)
        except ValueError as failure:
            plan = comp.CompensationPlan.empty().add("release", "run/0", _release)
            return (yield ctx.compensate(plan, failure=failure))
        return None

    run_id = "compensation-root-deadline"
    await _seed_run(network, run_id, timeout_at=60_000)
    worker = Worker(network, "group", "worker-a")
    worker.register("workflow", workflow, retry=NeverRetry())
    worker.register("charge", _charge, retry=NeverRetry())
    await _run_to_terminal(network, worker, run_id)

    record = await comp.Compensations(network).get(run_id)
    child = await network.send(
        _envelope(
            "promise.get",
            {"id": record.record.actions[0].compensation_child_id},
        )
    )
    assert child.data["promise"]["timeoutAt"] == 60_000


async def test_typed_connect_conflict_is_enriched_with_record() -> None:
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
    original_send = network.send

    async def conflict(envelope: Envelope) -> Any:
        if envelope.kind == "compensation.begin":
            raise CompensationPlanConflictError(
                409,
                envelope.kind,
                {"code": "compensation_plan_conflict"},
            )
        return await original_send(envelope)

    network.send = conflict  # type: ignore[method-assign]
    with pytest.raises(CompensationPlanConflictError) as caught:
        await namespace.begin(
            "run",
            pid="worker-a",
            version=version,
            original_failure=comp.CompensationFailureInput(value=Value()),
            actions=[
                comp.CompensationActionInput(
                    action_id="different", target_child_id="run/1"
                )
            ],
        )
    assert caught.value.record is not None
    assert caught.value.record.id == "run"


async def test_resolve_result_identifies_retained_resolution() -> None:
    network = LocalNetwork()
    await _seed_run(network, "run")
    version = await _acquire(network, "run")
    namespace = comp.Compensations(network)
    begun = await namespace.begin(
        "run",
        pid="worker-a",
        version=version,
        original_failure=comp.CompensationFailureInput(value=Value()),
        actions=[
            comp.CompensationActionInput(action_id="a", target_child_id="run/0"),
            comp.CompensationActionInput(action_id="b", target_child_id="run/1"),
        ],
    )
    action_a = begun.record.actions[0].action_id
    action_b = begun.record.actions[1].action_id
    await namespace.report_action(
        "run",
        pid="worker-a",
        version=version,
        action_id=action_a,
        outcome="unknown",
    )
    await namespace.report_action(
        "run",
        pid="worker-a",
        version=version,
        action_id=action_b,
        outcome="unknown",
    )
    await namespace.resolve(
        "run",
        action_id=action_a,
        resolution="mark_completed",
        action_outcome="completed",
    )
    replay_result = await namespace.resolve(
        "run",
        action_id=action_a,
        resolution="mark_completed",
        action_outcome="completed",
    )
    assert replay_result.intervention is not None
    assert replay_result.intervention.action_id == action_a
    assert replay_result.record.intervention is not None
    assert replay_result.record.intervention.action_id == action_b


async def test_plan_snapshots_definition_kwargs_on_every_builder_path() -> None:
    options = {"seat": "12A"}
    definition = comp.CompensationActionDefinition(
        action_key="release",
        target_child_id="run/0",
        run=_release,
        kwargs=options,
    )
    from_actions = comp.CompensationPlan.from_actions([definition])
    added = comp.CompensationPlan.empty().add(definition)
    parallel = comp.CompensationPlan.empty().parallel("g", [definition])
    options["seat"] = "14B"
    assert from_actions.resolve("run")[0].kwargs["seat"] == "12A"
    assert added.resolve("run")[0].kwargs["seat"] == "12A"
    assert parallel.resolve("run")[0].kwargs["seat"] == "12A"


class _TypedErrorNetwork(Network):
    def __init__(self, error: CompensationOpenError) -> None:
        self._error = error

    async def send(self, envelope: Envelope) -> ResponseEnvelope:
        raise self._error

    async def subscribe(self, subject: str, queue_group: str | None = None) -> Any:
        raise NotImplementedError

    async def close(self) -> None:
        return None


async def test_typed_transport_compensation_error_is_preserved() -> None:
    sentinel = object()
    error = CompensationOpenError(
        409,
        "promise.settle",
        {"code": "compensation_open"},
        record=sentinel,
    )
    client = Client(_TypedErrorNetwork(error), "group", "pid")
    with pytest.raises(CompensationOpenError) as caught:
        await client.promises.resolve("run", "value")
    assert caught.value is error
    assert caught.value.record is sentinel

    with pytest.raises(CompensationOpenError) as caught_reject:
        await client.promises.reject("run", "nope")
    assert caught_reject.value is error
    assert caught_reject.value.record is sentinel


class _RecordingNetwork(Network):
    def __init__(self) -> None:
        self.sent: list[Envelope] = []

    async def send(self, envelope: Envelope) -> ResponseEnvelope:
        self.sent.append(envelope.model_copy(deep=True))
        record = _record("run")
        record["intervention"] = {
            "actionId": "release",
            "failure": {"value": {}},
            "allowedResolutions": ["mark_completed", "mark_failed", "retry"],
            "status": "open",
            "openedAt": 1,
            "intentDigest": "i",
        }
        return _response(
            envelope.kind,
            200,
            {
                "compensation": record,
                "promise": _promise("run").model_dump(by_alias=True, exclude_none=True),
            },
        )

    async def subscribe(self, subject: str, queue_group: str | None = None) -> Any:
        raise NotImplementedError

    async def close(self) -> None:
        return None


async def test_open_intervention_materializes_default_resolutions() -> None:
    network = _RecordingNetwork()
    namespace = comp.Compensations(network)
    await namespace.open_intervention(
        "run",
        pid="worker-a",
        version=1,
        action_id="release",
        failure=comp.CompensationFailureInput(value=Value()),
    )
    assert network.sent[0].data["allowedResolutions"] == [
        "mark_completed",
        "mark_failed",
        "retry",
    ]

    network.sent.clear()
    await namespace.open_intervention(
        "run",
        pid="worker-a",
        version=1,
        action_id="release",
        failure=comp.CompensationFailureInput(value=Value()),
        allowed_resolutions=["mark_failed"],
    )
    assert network.sent[0].data["allowedResolutions"] == ["mark_failed"]


async def test_new_intervention_allowed_after_previous_resolution() -> None:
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
            comp.CompensationActionInput(action_id="a", target_child_id="run/0"),
            comp.CompensationActionInput(action_id="b", target_child_id="run/1"),
        ],
    )
    await namespace.report_action(
        "run",
        pid="worker-a",
        version=version,
        action_id="a",
        outcome="unknown",
    )
    await namespace.resolve(
        "run",
        action_id="a",
        resolution="mark_completed",
        action_outcome="completed",
    )
    opened = await namespace.open_intervention(
        "run",
        pid="worker-a",
        version=version,
        action_id="b",
        failure=comp.CompensationFailureInput(value=Value()),
    )
    assert opened.record.intervention is not None
    assert opened.record.intervention.action_id == "b"
    assert opened.record.intervention.status == "open"
    assert [entry.action_id for entry in opened.record.interventions] == ["a", "b"]


async def _begin_two_actions(
    network: LocalNetwork, namespace: comp.Compensations
) -> int:
    await _seed_run(network, "run")
    version = await _acquire(network, "run")
    await namespace.begin(
        "run",
        pid="worker-a",
        version=version,
        original_failure=comp.CompensationFailureInput(value=Value()),
        actions=[
            comp.CompensationActionInput(action_id="a", target_child_id="run/0"),
            comp.CompensationActionInput(action_id="b", target_child_id="run/1"),
        ],
    )
    return version


async def test_unknown_report_without_wait_clears_previous_action_wait() -> None:
    network = LocalNetwork()
    namespace = comp.Compensations(network)
    version = await _begin_two_actions(network, namespace)
    await namespace.report_action(
        "run",
        pid="worker-a",
        version=version,
        action_id="a",
        external_wait_id="w",
        wait_reason="waiting",
    )
    result = await namespace.report_action(
        "run",
        pid="worker-a",
        version=version,
        action_id="a",
        outcome="unknown",
    )
    assert result.record.external_wait_id is None
    assert result.record.wait_reason is None
    assert result.record.actions[0].external_wait_id is None


async def test_opening_intervention_for_other_action_clears_stale_wait() -> None:
    network = LocalNetwork()
    namespace = comp.Compensations(network)
    version = await _begin_two_actions(network, namespace)
    await namespace.report_action(
        "run",
        pid="worker-a",
        version=version,
        action_id="a",
        external_wait_id="w",
        wait_reason="waiting",
    )
    opened = await namespace.open_intervention(
        "run",
        pid="worker-a",
        version=version,
        action_id="b",
        failure=comp.CompensationFailureInput(value=Value()),
    )
    assert opened.record.blocking_action_id == "b"
    assert opened.record.external_wait_id is None
    assert opened.record.wait_reason is None


async def test_unknown_authorization_is_scoped_to_the_reported_action() -> None:
    network = LocalNetwork()
    namespace = comp.Compensations(network)
    version = await _begin_two_actions(network, namespace)
    await namespace.report_action(
        "run", pid="worker-a", version=version, action_id="a", outcome="unknown"
    )
    await namespace.resolve("run", action_id="a", resolution="retry")
    await namespace.open_intervention(
        "run",
        pid="worker-a",
        version=version,
        action_id="b",
        failure=comp.CompensationFailureInput(value=Value()),
    )
    await namespace.resolve("run", action_id="b", resolution="retry")
    settled = await namespace.report_action(
        "run", pid="worker-a", version=version, action_id="a", outcome="completed"
    )
    assert settled.record.actions[0].outcome == "completed"


async def test_second_intervention_keeps_action_resolution_policy() -> None:
    network = LocalNetwork()
    namespace = comp.Compensations(network)
    version = await _begin_two_actions(network, namespace)
    await namespace.report_action(
        "run", pid="worker-a", version=version, action_id="a", outcome="unknown"
    )
    await namespace.resolve(
        "run", action_id="a", resolution="mark_completed", action_outcome="completed"
    )
    await namespace.open_intervention(
        "run",
        pid="worker-a",
        version=version,
        action_id="b",
        failure=comp.CompensationFailureInput(value=Value()),
        allowed_resolutions=["retry"],
    )
    await namespace.resolve("run", action_id="b", resolution="retry")
    await namespace.report_action(
        "run", pid="worker-a", version=version, action_id="b", outcome="unknown"
    )
    result = await namespace.report_action(
        "run", pid="worker-a", version=version, action_id="b", outcome="unknown"
    )
    assert result.record.intervention is not None
    assert result.record.intervention.status == "open"
    assert result.record.intervention.allowed_resolutions == ["retry"]


async def test_handler_outcome_uses_retained_compensation_record() -> None:
    network = LocalNetwork()
    events: list[Any] = []

    def workflow(ctx: Context) -> Any:
        charge_child = ctx.next_child_id()
        try:
            yield ctx.step(_charge)
        except ValueError as failure:
            plan = comp.CompensationPlan.empty().add("release", "run/0", _release)
            yield ctx.compensate(plan, failure=failure, failure_child_id=charge_child)
            return {"status": "done"}
        return None

    run_id = "compensation-handler-outcome"
    await _seed_run(network, run_id)
    worker = Worker(network, "group", "worker-a", event_observer=events.append)
    worker.register("workflow", workflow, retry=NeverRetry())
    worker.register("charge", _charge, retry=NeverRetry())
    worker._start_event_dispatcher()
    await worker._execute_task(run_id, 0)
    await worker.stop()

    finished = [event for event in events if isinstance(event, HandlerFinished)]
    assert len(finished) == 1
    assert finished[0].outcome is HandlerOutcome.COMPLETED


async def test_timeout_notification_survives_failed_compensation_read() -> None:
    clock = ManualClock(0)
    network = LocalNetwork(clock=clock)
    sub = await network.subscribe("listener-subject")
    await network.send(
        _envelope(
            "promise.create",
            {
                "id": "external-1",
                "timeoutAt": 5_000,
                "param": Value().model_dump(by_alias=True, exclude_none=True),
                "tags": {"workflow:external": "true"},
            },
        )
    )
    registered = await network.send(
        _envelope(
            "promise.register_listener",
            {"awaited": "external-1", "address": "listener-subject"},
        )
    )
    assert registered.head.status == 200
    clock.advance_to_ms(5_001)

    status, _ = await _error(
        network.send(_envelope("compensation.get", {"id": "missing"}))
    )
    assert status == 404
    for _ in range(5):
        await asyncio.sleep(0)
    assert not sub._queue.empty()
    await sub.unsubscribe()
