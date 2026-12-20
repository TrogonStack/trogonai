"""Protected-origin compensation and cancellation behavior."""

from __future__ import annotations

import base64
import json
import time
from typing import Any

import pytest

import durable_nats_sdk.compensation as comp
from durable_nats_sdk.cancellation import CancelCleanup, CancelEffect
from durable_nats_sdk.client import Client
from durable_nats_sdk.codec import ProtectedCodec
from durable_nats_sdk.context import Context
from durable_nats_sdk.durable import (
    CoroutineEngine,
    _make_envelope,
    interrupted_value,
)
from durable_nats_sdk.effects import CompensationEffect
from durable_nats_sdk.errors import (
    AuthenticationFailed,
    KeyNotFound,
    UnsupportedEnvelope,
)
from durable_nats_sdk.local_network import LocalNetwork
from durable_nats_sdk.network import Network
from durable_nats_sdk.protection import KEY_ALIAS_HEADER, KeyEntry, PayloadProtection
from durable_nats_sdk.replay import replay, replay_pending
from durable_nats_sdk.report import Completed, Corrupt, Failed
from durable_nats_sdk.retry import NeverRetry
from durable_nats_sdk.wire import (
    VERSION,
    DurablePromise,
    ResponseEnvelope,
    ResponseHead,
    Value,
)
from tests._timeouts import HANG_DEADLINE

pytestmark = pytest.mark.asyncio

ORIGIN = "orders"
SENTINEL = "PROTECTED-COMPENSATION-APPLICATION-DATA"
EVIDENCE_2048 = "e" * 2048


def _key(value: int) -> bytes:
    return bytes([value]) * 32


def _config() -> PayloadProtection:
    return PayloadProtection(
        {
            ORIGIN: {
                "current": "k2",
                "keys": {"k2": KeyEntry(_key(3), _key(4))},
            }
        }
    )


def _codec(protection: PayloadProtection | None = None) -> ProtectedCodec:
    return ProtectedCodec(ORIGIN, protection or _config())


def _envelope(kind: str, data: dict[str, Any]) -> Any:
    return _make_envelope(kind, data)


class _CancellationNetwork(Network):
    def __init__(self) -> None:
        self.sent: list[Any] = []

    async def send(self, envelope: Any) -> ResponseEnvelope:
        self.sent.append(envelope)
        stage = {
            "cancel.request": "accepted",
            "cancel.ack": "acknowledged",
            "cancel.reconcile": "reconciled",
        }[envelope.kind]
        record = {
            "id": envelope.data["id"],
            "cancelId": "cancel-1",
            "rootId": envelope.data["id"],
            "rootCancelId": "cancel-1",
            "stage": stage,
            "winner": "canceled",
            "reason": {
                "version": 1,
                "code": "operator",
                "detail": "operator requested cancellation",
                "requester": "operator",
                "requesterAuthenticated": False,
                "requestedAt": 1,
            },
            "effect": {"certainty": "unknown"},
            "children": [],
            "detached": [],
            "childrenTruncated": False,
            "detachedTruncated": False,
            "acceptedAt": 1,
            "rootState": "rejected_canceled",
            "intentDigest": "digest",
        }
        promise = {
            "id": envelope.data["id"],
            "state": "rejected_canceled",
            "param": {},
            "value": {},
            "tags": {},
            "timeoutAt": 10_000,
            "createdAt": 1,
        }
        return ResponseEnvelope(
            kind=envelope.kind,
            head=ResponseHead(corrId="corr", status=200, version=VERSION),
            data={
                "cancellation": record,
                "promise": promise,
                "created": envelope.kind == "cancel.request",
            },
        )

    async def subscribe(self, subject: str, queue_group: str | None = None) -> Any:
        raise NotImplementedError

    async def close(self) -> None:
        return None


def _execute(task_id: str) -> bytes:
    return json.dumps(
        {
            "kind": "execute",
            "head": {"serverUrl": ""},
            "data": {"task": {"id": task_id, "version": 0}},
        }
    ).encode()


def _seed_task(
    client: Client,
    task_id: str,
    func: str,
    args: list[Any],
) -> None:
    codec = client._codec
    param = codec.encode(
        {"func": func, "args": args, "kwargs": {}},
        promise_id=task_id,
        field="param",
    )
    now = int(time.time() * 1000)
    client._network._promises[task_id] = {
        "id": task_id,
        "state": "pending",
        "param": param.model_dump_wire(),
        "value": {},
        "tags": {"workflow:fn": func},
        "timeoutAt": now + 3_600_000,
        "createdAt": now,
    }
    client._network._tasks[task_id] = {
        "id": task_id,
        "state": "pending",
        "version": 0,
        "resumes": [],
        "ttl": 30_000,
        "pid": None,
    }


def _reserve(ctx: Context, seat: str) -> str:
    return seat


def _charge(ctx: Context) -> None:
    raise ValueError(SENTINEL)


def _release(ctx: Context) -> None:
    return None


def _failed(ctx: Context) -> None:
    raise RuntimeError("provider declined")


def _unknown_without_evidence(ctx: Context) -> None:
    raise comp.CompensationActionUnknownError("provider timed out")


def _unknown_with_evidence(ctx: Context) -> None:
    raise comp.CompensationActionUnknownError(
        "provider timed out", "provider request timed out"
    )


def _unknown_with_large_evidence(ctx: Context) -> None:
    raise comp.CompensationActionUnknownError("provider timed out", EVIDENCE_2048)


def _workflow_for(action: Any, *, evidence: Any = None) -> Any:
    def workflow(ctx: Context) -> Any:
        reserve_child = ctx.next_child_id()
        yield ctx.step(_reserve, "12A")
        charge_child = ctx.next_child_id()
        try:
            yield ctx.step(_charge)
        except ValueError as failure:
            definition = comp.CompensationActionDefinition(
                action_key="release",
                target_child_id=reserve_child,
                run=action,
                evidence=evidence,
            )
            return (
                yield ctx.compensate(
                    comp.CompensationPlan.empty().add(definition),
                    failure=failure,
                    failure_child_id=charge_child,
                )
            )

    return workflow


async def _run_protected(
    client: Client,
    run_id: str,
    action: Any,
    *,
    evidence: Any = None,
) -> Any:
    workflow = _workflow_for(action, evidence=evidence)
    worker = client.worker()
    worker.register("reserve", _reserve, retry=NeverRetry())
    worker.register("charge", _charge, retry=NeverRetry())
    worker.register("release", action, retry=NeverRetry())
    worker.register("workflow", workflow, retry=NeverRetry())
    _seed_task(client, run_id, "workflow", [])
    await worker._handle_message(_execute(run_id))
    return worker


def _tamper_ciphertext(value: Value) -> dict[str, Any]:
    wire = value.model_dump_wire()
    padding = "=" * ((4 - len(wire["data"]) % 4) % 4)
    envelope = json.loads(base64.urlsafe_b64decode(wire["data"] + padding))
    ciphertext = envelope["ciphertext"]
    envelope["ciphertext"] = ("A" if ciphertext[:1] != "A" else "B") + ciphertext[1:]
    wire["data"] = (
        base64.urlsafe_b64encode(json.dumps(envelope, separators=(",", ":")).encode())
        .rstrip(b"=")
        .decode()
    )
    return wire


def _decode_rejected_or_none(
    codec: ProtectedCodec,
    value: Value,
    promise_id: str,
) -> Any:
    try:
        return codec.decode(
            value,
            promise_id=promise_id,
            field="value",
            outcome="rejected",
        )
    except AuthenticationFailed:
        return None


def _child(
    child_id: str,
    state: str,
    value: Value,
) -> DurablePromise:
    return DurablePromise(
        id=child_id,
        state=state,
        param=Value(),
        value=value,
        tags={},
        timeoutAt=10_000,
        createdAt=1,
        settledAt=2,
    )


def _action(child_id: str = "run/compensation/action") -> comp.CompensationAction:
    return comp.CompensationAction(
        actionId="action",
        targetChildId="run/0",
        compensationChildId=child_id,
        state="in_progress",
    )


def _definition() -> comp.ResolvedCompensationAction:
    return comp.ResolvedCompensationAction(
        action_key="release",
        target_child_id="run/0",
        run=_release,
        action_id="action",
    )


async def test_protected_compensation_plan_completes_with_sealed_values() -> None:
    async with Client.local(group=ORIGIN, payload_protection=_config()) as client:
        await _run_protected(client, "run-completed", _release)

        current = await client.compensations.get("run-completed")
        assert current.record.outcome == "completed"
        action = current.record.actions[0]
        assert action.outcome == "completed"

        root = await client.promises.get("run-completed")
        child = await client.promises.get(action.compensation_child_id)
        assert root.state == "rejected"
        assert root.value.headers is not None
        assert root.value.headers[KEY_ALIAS_HEADER] == "k2"
        assert child.value.headers is not None
        assert child.value.headers[KEY_ALIAS_HEADER] == "k2"
        assert (
            _codec().decode(
                child.value,
                promise_id=child.id,
                field="value",
                outcome="resolved",
            )
            is None
        )
        assert SENTINEL not in json.dumps(current.record.model_dump(by_alias=True))
        assert SENTINEL not in json.dumps(root.model_dump(by_alias=True))
        assert SENTINEL not in json.dumps(child.model_dump(by_alias=True))


async def test_protected_compensation_child_failure_is_resealed_for_root() -> None:
    async with Client.local(group=ORIGIN, payload_protection=_config()) as client:
        run_id = "run-root-child-failure"
        await _run_protected(client, run_id, _release)

        current = await client.compensations.get(run_id)
        original = current.record.original_failure
        assert original.child_id == f"{run_id}/1"

        codec = _codec()
        decoded = codec.decode(
            original.value,
            promise_id=run_id,
            field="value",
            outcome="rejected",
        )
        assert decoded["name"] == "ValueError"
        assert decoded["message"] == SENTINEL

        with pytest.raises(AuthenticationFailed):
            codec.decode(
                original.value,
                promise_id=original.child_id,
                field="value",
                outcome="rejected",
            )


async def test_resolve_reseals_child_failure_for_root() -> None:
    async with Client.local(group=ORIGIN, payload_protection=_config()) as client:
        run_id = "run-resolve-child-source"
        child_id = f"{run_id}/1"
        await client.promises.create(child_id)
        await client.promises.reject(child_id, ValueError(SENTINEL))
        engine = CoroutineEngine(
            client._network,
            client._codec,
            {},
            run_id,
            "pid",
        )
        effect = CompensationEffect(
            run_id=run_id,
            failure=ValueError(SENTINEL),
            failure_child_id=child_id,
        )

        resolved = await engine._resolve_compensation_original_failure(effect)

        assert resolved.child_id == child_id
        decoded = _decode_rejected_or_none(client._codec, resolved.value, run_id)
        assert decoded is not None
        assert decoded["name"] == "ValueError"
        assert decoded["message"] == SENTINEL
        with pytest.raises(AuthenticationFailed):
            client._codec.decode(
                resolved.value,
                promise_id=child_id,
                field="value",
                outcome="rejected",
            )


async def test_resolve_keeps_child_error_kind_when_resealing() -> None:
    async with Client.local(group=ORIGIN, payload_protection=_config()) as client:
        run_id = "run-resolve-child-kind"
        child_id = f"{run_id}/1"
        await client.promises.create(child_id)
        await client.promises.reject(child_id, ValueError(SENTINEL))
        client._network._promises[child_id]["value"] = interrupted_value(
            client._codec, child_id
        ).model_dump_wire()
        engine = CoroutineEngine(
            client._network,
            client._codec,
            {},
            run_id,
            "pid",
        )
        effect = CompensationEffect(
            run_id=run_id,
            failure=ValueError(SENTINEL),
            failure_child_id=child_id,
        )

        resolved = await engine._resolve_compensation_original_failure(effect)

        assert resolved.value.headers is not None
        assert resolved.value.headers["workflow:error"] == "interrupted"
        decoded = _decode_rejected_or_none(client._codec, resolved.value, run_id)
        assert decoded is not None
        assert decoded["name"] == "Interrupted"


@pytest.mark.parametrize("state", ["rejected_timedout", "rejected_canceled"])
async def test_resolve_seals_workflow_failure_when_child_has_lifecycle_settlement(
    state: str,
) -> None:
    async with Client.local(group=ORIGIN, payload_protection=_config()) as client:
        run_id = f"run-resolve-lifecycle-{state}"
        child_id = f"{run_id}/1"
        await client.promises.create(child_id)
        client._network._promises[child_id]["state"] = state
        client._network._promises[child_id]["value"] = {}
        engine = CoroutineEngine(
            client._network,
            client._codec,
            {},
            run_id,
            "pid",
        )
        effect = CompensationEffect(
            run_id=run_id,
            failure=ValueError(SENTINEL),
            failure_child_id=child_id,
        )

        resolved = await engine._resolve_compensation_original_failure(effect)

        assert resolved.child_id == child_id
        assert resolved.value.headers is not None
        assert resolved.value.headers["workflow:error"] == "application"
        decoded = _decode_rejected_or_none(client._codec, resolved.value, run_id)
        assert decoded is not None
        assert decoded["name"] == "ValueError"
        assert decoded["message"] == SENTINEL


async def test_protected_compensation_raw_failure_is_sealed_for_root() -> None:
    async with Client.local(group=ORIGIN, payload_protection=_config()) as client:

        def workflow(ctx: Context) -> Any:
            reserve_child = ctx.next_child_id()
            yield ctx.step(_reserve, "12A")
            try:
                raise ValueError(SENTINEL)
            except ValueError as failure:
                yield ctx.compensate(
                    comp.CompensationPlan.empty().add(
                        "release", reserve_child, _release
                    ),
                    failure=failure,
                )
                raise

        worker = client.worker()
        worker.register("reserve", _reserve, retry=NeverRetry())
        worker.register("release", _release, retry=NeverRetry())
        worker.register("workflow", workflow, retry=NeverRetry())
        run_id = "run-root-raw-failure"
        _seed_task(client, run_id, "workflow", [])
        await worker._handle_message(_execute(run_id))

        current = await client.compensations.get(run_id)
        original = current.record.original_failure
        assert original.child_id == f"{run_id}/0"
        codec = _codec()
        decoded = codec.decode(
            original.value,
            promise_id=run_id,
            field="value",
            outcome="rejected",
        )
        assert decoded["name"] == "ValueError"
        assert decoded["message"] == SENTINEL
        with pytest.raises(AuthenticationFailed):
            codec.decode(
                original.value,
                promise_id=original.child_id,
                field="value",
                outcome="rejected",
            )

        report = await replay(
            client._network,
            {"workflow": workflow, "reserve": _reserve, "release": _release},
            run_id,
            payload_protection=_config(),
            origin=ORIGIN,
        )
        assert isinstance(report.outcome, Failed)
        assert report.outcome.matches_stored is True


async def test_resolve_raw_failure_uses_root_id_with_child_metadata() -> None:
    async with Client.local(group=ORIGIN, payload_protection=_config()) as client:
        run_id = "run-resolve-raw-source"
        child_id = f"{run_id}/0"
        await client.promises.create(child_id)
        await client.promises.resolve(child_id, "12A")
        engine = CoroutineEngine(
            client._network,
            client._codec,
            {},
            run_id,
            "pid",
        )
        effect = CompensationEffect(
            run_id=run_id,
            failure=ValueError(SENTINEL),
            failure_child_id=child_id,
        )

        resolved = await engine._resolve_compensation_original_failure(effect)

        assert resolved.child_id == child_id
        decoded = _decode_rejected_or_none(client._codec, resolved.value, run_id)
        assert decoded is not None
        assert decoded["name"] == "ValueError"
        assert decoded["message"] == SENTINEL
        with pytest.raises(AuthenticationFailed):
            client._codec.decode(
                resolved.value,
                promise_id=child_id,
                field="value",
                outcome="rejected",
            )


async def test_protected_compensated_root_handle_result_raises_failure() -> None:
    async with Client.local(group=ORIGIN, payload_protection=_config()) as client:
        run_id = "run-root-handle-result"
        await _run_protected(client, run_id, _release)

        with pytest.raises(ValueError) as caught:
            await client.promises.handle(run_id).result(timeout=HANG_DEADLINE)

        assert type(caught.value) is ValueError
        assert str(caught.value) == f"promise rejected: ValueError: {SENTINEL}"


async def test_protected_unknown_action_without_evidence_uses_sealed_marker() -> None:
    async with Client.local(group=ORIGIN, payload_protection=_config()) as client:
        await _run_protected(client, "run-unknown-empty", _unknown_without_evidence)

        current = await client.compensations.get("run-unknown-empty")
        action = current.record.actions[0]
        assert action.outcome == "unknown"
        assert action.evidence is None
        child = await client.promises.get(action.compensation_child_id)
        assert child.value.headers is not None
        assert child.value.headers[KEY_ALIAS_HEADER] == "k2"
        assert child.value.headers["workflow:error"] == "application"
        assert comp.COMPENSATION_UNKNOWN_HEADER not in child.value.headers
        assert comp.COMPENSATION_UNKNOWN_EVIDENCE_HEADER not in child.value.headers
        decoded = _codec().decode(
            child.value,
            promise_id=child.id,
            field="value",
            outcome="rejected",
        )
        assert decoded == {
            "name": "CompensationActionUnknownError",
            "message": "provider timed out",
            "detail": {"compensationOutcome": "unknown"},
        }


async def test_protected_unknown_action_reports_operator_evidence() -> None:
    async with Client.local(group=ORIGIN, payload_protection=_config()) as client:
        await _run_protected(client, "run-unknown", _unknown_with_evidence)

        current = await client.compensations.get("run-unknown")
        action = current.record.actions[0]
        assert action.outcome == "unknown"
        assert action.evidence == "provider request timed out"
        child = await client.promises.get(action.compensation_child_id)
        decoded = _codec().decode(
            child.value,
            promise_id=child.id,
            field="value",
            outcome="rejected",
        )
        assert decoded["detail"] == {
            "compensationOutcome": "unknown",
            "evidence": "provider request timed out",
        }


async def test_protected_unknown_action_accepts_evidence_at_the_limit() -> None:
    async with Client.local(group=ORIGIN, payload_protection=_config()) as client:
        await _run_protected(client, "run-unknown-limit", _unknown_with_large_evidence)

        current = await client.compensations.get("run-unknown-limit")
        action = current.record.actions[0]
        assert action.outcome == "unknown"
        assert action.evidence == EVIDENCE_2048


def test_unknown_failure_writer_enforces_evidence_bounds() -> None:
    failure = comp.compensation_unknown_failure("provider timed out", EVIDENCE_2048)
    encoded = _codec().encode_failure(
        failure,
        promise_id="run/compensation/action",
        field="value",
    )
    decoded = _codec().decode(
        encoded,
        promise_id="run/compensation/action",
        field="value",
        outcome="rejected",
    )
    assert decoded["detail"]["evidence"] == EVIDENCE_2048

    for evidence in ("x" * 2049, "bad\x00evidence"):
        with pytest.raises(ValueError):
            comp.compensation_unknown_failure("provider timed out", evidence)


def test_unknown_marker_parser_rejects_invalid_evidence_without_losing_outcome() -> (
    None
):
    for evidence in (7, "x" * 2049, "bad\x00evidence", ""):
        marker = comp.compensation_unknown_from_failure(
            {
                "name": "CompensationActionUnknownError",
                "message": "provider timed out",
                "detail": {
                    "compensationOutcome": "unknown",
                    "evidence": evidence,
                },
            }
        )
        assert marker.unknown is True
        assert marker.evidence is None

    assert (
        comp.compensation_unknown_from_failure(
            {"detail": {"compensationOutcome": "failed", "evidence": "ok"}}
        ).unknown
        is False
    )


async def test_protected_authenticated_rejection_is_failed_not_unknown() -> None:
    async with Client.local(group=ORIGIN, payload_protection=_config()) as client:
        await _run_protected(client, "run-failed", _failed)

        current = await client.compensations.get("run-failed")
        action = current.record.actions[0]
        assert action.outcome == "failed"
        assert action.evidence is None
        child = await client.promises.get(action.compensation_child_id)
        decoded = _codec().decode(
            child.value,
            promise_id=child.id,
            field="value",
            outcome="rejected",
        )
        assert decoded["name"] == "RuntimeError"
        assert decoded["message"] == "provider declined"


def test_protected_interrupted_rejection_without_marker_is_failed() -> None:
    codec = _codec()
    child_id = "run/compensation/action"
    child = _child(
        child_id,
        "rejected",
        interrupted_value(codec, child_id),
    )
    engine = CoroutineEngine(LocalNetwork(), codec, {}, "run", "pid")

    outcome = engine._settled_compensation_outcome(
        child,
        _action(child_id),
        _definition(),
    )

    assert outcome["outcome"] == "failed"


@pytest.mark.parametrize(
    "header",
    [
        comp.COMPENSATION_UNKNOWN_HEADER,
        comp.COMPENSATION_UNKNOWN_EVIDENCE_HEADER,
    ],
)
def test_protected_value_with_compensation_header_is_forbidden(header: str) -> None:
    value = Value(
        headers={
            KEY_ALIAS_HEADER: "k2",
            "workflow:error": "application",
            header: "unknown",
        },
        data="AAAA",
    )
    with pytest.raises(UnsupportedEnvelope) as caught:
        _codec().decode(
            value,
            promise_id="run",
            field="value",
            outcome="rejected",
        )
    assert caught.value.reason == "forbidden_clear_metadata"


def test_tampered_action_value_propagates_instead_of_classifying() -> None:
    codec = _codec()
    sealed = codec.encode_failure(
        comp.compensation_unknown_failure("provider timed out", "provider timeout"),
        promise_id="run/compensation/action",
        field="value",
    )
    child = _child(
        "run/compensation/action",
        "rejected",
        Value.model_validate(_tamper_ciphertext(sealed)),
    )
    engine = CoroutineEngine(LocalNetwork(), codec, {}, "run", "pid")

    with pytest.raises(AuthenticationFailed):
        engine._settled_compensation_outcome(
            child,
            _action(),
            _definition(),
        )


def test_missing_action_key_propagates_instead_of_classifying() -> None:
    writer = _codec(
        PayloadProtection(
            {
                ORIGIN: {
                    "current": "k9",
                    "keys": {"k9": KeyEntry(_key(7), _key(8))},
                }
            }
        )
    )
    reader = _codec(_config())
    sealed = writer.encode_failure(
        comp.compensation_unknown_failure("provider timed out", "provider timeout"),
        promise_id="run/compensation/action",
        field="value",
    )
    child = _child("run/compensation/action", "rejected", sealed)
    engine = CoroutineEngine(LocalNetwork(), reader, {}, "run", "pid")

    with pytest.raises(KeyNotFound):
        engine._settled_compensation_outcome(
            child,
            _action(),
            _definition(),
        )


async def test_tampered_action_value_parks_the_worker() -> None:
    async with Client.local(group=ORIGIN, payload_protection=_config()) as client:
        worker = await _run_protected(
            client,
            "run-tampered-action",
            _unknown_with_evidence,
        )
        current = await client.compensations.get("run-tampered-action")
        child_id = current.record.actions[0].compensation_child_id
        child = await client.promises.get(child_id)
        client._network._promises[child_id]["value"] = _tamper_ciphertext(child.value)
        del client._network._compensations["run-tampered-action"]
        version = client._network._tasks["run-tampered-action"]["version"]
        released = await client._network.send(
            _envelope(
                "task.release",
                {"id": "run-tampered-action", "version": version},
            )
        )

        await worker._execute_task(
            "run-tampered-action",
            int(released.data["task"]["version"]),
        )

        assert worker._parked_tasks["run-tampered-action"] == ("authentication_failed")
        root = await client.promises.get("run-tampered-action")
        assert root.is_pending


async def test_replay_and_batch_replay_authenticate_compensation_values() -> None:
    async with Client.local(group=ORIGIN, payload_protection=_config()) as client:
        workflow = _workflow_for(_release)
        await _run_protected(client, "run-replay", _release)
        registry = {
            "workflow": workflow,
            "reserve": _reserve,
            "charge": _charge,
            "release": _release,
        }

        report = await replay(
            client._network,
            registry,
            "run-replay",
            payload_protection=_config(),
            origin=ORIGIN,
        )
        assert isinstance(report.outcome, Completed)
        assert SENTINEL not in str(report)

        child_id = comp.compensation_child_id(
            "run-replay",
            comp.compensation_action_id("run-replay", "run-replay/0", "release"),
        )
        child = await client.promises.get(child_id)
        client._network._promises[child_id]["value"] = _tamper_ciphertext(child.value)

        tampered = await replay(
            client._network,
            registry,
            "run-replay",
            payload_protection=_config(),
            origin=ORIGIN,
        )
        assert type(tampered.outcome).__name__ == "Corrupt"


async def test_batch_replay_of_open_protected_compensation_is_not_corrupt() -> None:
    async with Client.local(group=ORIGIN, payload_protection=_config()) as client:
        workflow = _workflow_for(_unknown_with_evidence)
        await _run_protected(client, "run-batch-replay", _unknown_with_evidence)
        summary = await replay_pending(
            client._network,
            {
                "workflow": workflow,
                "reserve": _reserve,
                "charge": _charge,
                "release": _unknown_with_evidence,
            },
            "workflow",
            payload_protection=_config(),
            origin=ORIGIN,
        )

        assert sum(summary.counts.values()) == 1
        assert summary.counts.get("Corrupt") is None

        current = await client.compensations.get("run-batch-replay")
        client._network._compensations["run-batch-replay"]["originalFailure"][
            "childId"
        ] = "run-batch-replay/0"
        rewritten = await replay_pending(
            client._network,
            {
                "workflow": workflow,
                "reserve": _reserve,
                "charge": _charge,
                "release": _unknown_with_evidence,
            },
            "workflow",
            payload_protection=_config(),
            origin=ORIGIN,
        )
        assert sum(rewritten.counts.values()) == 1
        assert rewritten.counts.get("Corrupt") is None

        child_id = current.record.actions[0].compensation_child_id
        child = await client.promises.get(child_id)
        client._network._promises[child_id]["value"] = _tamper_ciphertext(child.value)

        tampered = await replay_pending(
            client._network,
            {
                "workflow": workflow,
                "reserve": _reserve,
                "charge": _charge,
                "release": _unknown_with_evidence,
            },
            "workflow",
            payload_protection=_config(),
            origin=ORIGIN,
        )

        assert tampered.counts.get("Corrupt") == 1
        assert tampered.safe_to_deploy is False


async def test_replay_ignores_rewritten_original_failure_child_id() -> None:
    async with Client.local(group=ORIGIN, payload_protection=_config()) as client:
        run_id = "run-child-id-metadata"
        workflow = _workflow_for(_release)
        await _run_protected(client, run_id, _release)
        client._network._compensations[run_id]["originalFailure"]["childId"] = (
            f"{run_id}/0"
        )

        report = await replay(
            client._network,
            {
                "workflow": workflow,
                "reserve": _reserve,
                "charge": _charge,
                "release": _release,
            },
            run_id,
            payload_protection=_config(),
            origin=ORIGIN,
        )

        assert isinstance(report.outcome, Completed)


async def test_replay_does_not_authenticate_root_with_child_id() -> None:
    async with Client.local(group=ORIGIN, payload_protection=_config()) as client:
        run_id = "run-child-id-swap"
        workflow = _workflow_for(_release)
        await _run_protected(client, run_id, _release)
        other_child_id = f"{run_id}/0"
        codec = _codec()
        swapped = codec.encode_failure(
            {"name": "ValueError", "message": SENTINEL},
            error_kind="application",
            promise_id=other_child_id,
            field="value",
        )
        swapped_wire = swapped.model_dump_wire()
        client._network._compensations[run_id]["originalFailure"] = {
            "childId": other_child_id,
            "value": swapped_wire,
        }
        client._network._promises[run_id]["value"] = swapped_wire

        report = await replay(
            client._network,
            {
                "workflow": workflow,
                "reserve": _reserve,
                "charge": _charge,
                "release": _release,
            },
            run_id,
            payload_protection=_config(),
            origin=ORIGIN,
        )

        assert isinstance(report.outcome, Corrupt)


async def test_tampered_child_failure_propagates_instead_of_resealing() -> None:
    async with Client.local(group=ORIGIN, payload_protection=_config()) as client:
        run_id = "run-tampered-source"
        child_id = f"{run_id}/1"
        await client.promises.create(child_id)
        child = await client.promises.reject(child_id, ValueError(SENTINEL))
        client._network._promises[child_id]["value"] = _tamper_ciphertext(child.value)
        engine = CoroutineEngine(
            client._network,
            client._codec,
            {},
            run_id,
            "pid",
        )
        effect = CompensationEffect(
            run_id=run_id,
            failure=ValueError(SENTINEL),
            failure_child_id=child_id,
        )

        with pytest.raises(AuthenticationFailed):
            await engine._resolve_compensation_original_failure(effect)


async def test_batch_replay_authenticates_the_original_failure() -> None:
    async with Client.local(group=ORIGIN, payload_protection=_config()) as client:
        workflow = _workflow_for(_unknown_with_evidence)
        await _run_protected(client, "run-batch-original", _unknown_with_evidence)
        stored = client._network._compensations["run-batch-original"][
            "originalFailure"
        ]["value"]
        decoded = _codec().decode(
            Value.model_validate(stored),
            promise_id="run-batch-original",
            field="value",
            outcome="rejected",
        )
        assert decoded["name"] == "ValueError"
        assert decoded["message"] == SENTINEL
        client._network._compensations["run-batch-original"]["originalFailure"][
            "value"
        ] = _tamper_ciphertext(Value.model_validate(stored))

        summary = await replay_pending(
            client._network,
            {
                "workflow": workflow,
                "reserve": _reserve,
                "charge": _charge,
                "release": _unknown_with_evidence,
            },
            "workflow",
            payload_protection=_config(),
            origin=ORIGIN,
        )

        assert summary.counts.get("Corrupt") == 1
        assert summary.safe_to_deploy is False


async def test_cancellation_operations_are_allowed_in_protected_origin() -> None:
    network = _CancellationNetwork()
    client = Client(network, ORIGIN, "pid", payload_protection=_config())

    canceled = await client.cancellations.cancel(
        "run-cancel",
        code="operator",
        detail="operator requested cancellation",
        requester="operator",
    )
    assert canceled.cancellation.winner == "canceled"

    acknowledged = await client.cancellations._ack(
        "run-cancel",
        "worker-a",
        1,
        CancelEffect(certainty="unknown", evidence="worker observed effect"),
        CancelCleanup(outcome="completed"),
    )
    assert acknowledged is not None
    assert acknowledged.cancellation.stage == "acknowledged"

    reconciled = await client.cancellations.reconcile(
        "run-cancel",
        outcome="effect_kept",
        evidence="provider confirms effect",
    )
    assert reconciled.cancellation.stage == "reconciled"
    assert [envelope.kind for envelope in network.sent] == [
        "cancel.request",
        "cancel.ack",
        "cancel.reconcile",
    ]
