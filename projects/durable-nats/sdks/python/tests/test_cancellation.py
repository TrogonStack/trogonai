"""Offline coverage for durable run cancellation."""

from __future__ import annotations

import asyncio
import gc
import json
import re
from pathlib import Path
from typing import Any

import httpx
import pytest

from durable_nats_sdk.cancellation import (
    CANCEL_REASON_VERSION,
    CancelCleanup,
    CancelEffect,
    CancellationNotice,
    CancellationRecord,
    CancellationState,
    Cancellations,
    CleanupEffect,
)
from durable_nats_sdk.client import Client
from durable_nats_sdk.codec import JsonCodec
from durable_nats_sdk.connect_network import (
    ConnectNetwork,
    _build_http_body,
    _reconstruct_response,
)
from durable_nats_sdk.context import Context
from durable_nats_sdk.durable import CoroutineEngine
from durable_nats_sdk.effects import (
    ExternalWaitEffect,
    LfcEffect,
    LfiEffect,
    SleepEffect,
    VersionEffect,
)
from durable_nats_sdk.errors import (
    AckConflictError,
    CancelIdConflictError,
    CleanupHookAlreadyRegisteredError,
    LeaseHolderMismatchError,
    NotAcquiredError,
    ParentCanceledError,
    ReconcileConflictError,
    RunCanceledError,
    SuspendRefusedError,
    UnsupportedReasonVersionError,
    CancellationNotFoundError,
    cancellation_error_from_reply,
)
from durable_nats_sdk.journal import CallIdentity
from durable_nats_sdk.local_network import LocalNetwork, UnsupportedLocalOperationError
from durable_nats_sdk.network import Network, ServerError
from durable_nats_sdk.retry import DEFAULT_RETRY
from durable_nats_sdk.waits import EXTERNAL_WAIT_TIMEOUT_AT, ExternalWaitId
from durable_nats_sdk.wire import (
    VERSION,
    Envelope,
    Head,
    ResponseEnvelope,
    ResponseHead,
)
from durable_nats_sdk.worker import Worker, _heartbeat_loop
from tests._timeouts import HANG_DEADLINE

pytestmark = pytest.mark.asyncio


def _promise(promise_id: str = "run", state: str = "rejected_canceled") -> dict[str, Any]:
    return {
        "id": promise_id,
        "state": state,
        "param": {},
        "value": {},
        "tags": {},
        "timeoutAt": 10_000,
        "createdAt": 1,
    }


def _record(run_id: str = "run", **overrides: Any) -> dict[str, Any]:
    record = {
        "id": run_id,
        "cancelId": "cancel-1",
        "rootId": run_id,
        "rootCancelId": "cancel-1",
        "stage": "accepted",
        "winner": "canceled",
        "reason": {
            "version": 1,
            "code": "user",
            "detail": "stop",
            "requesterAuthenticated": False,
            "requestedAt": 1,
        },
        "lease": None,
        "effect": {"certainty": "none"},
        "children": [],
        "detached": [],
        "childrenTruncated": False,
        "detachedTruncated": False,
        "acceptedAt": 1,
        "rootState": "rejected_canceled",
        "intentDigest": "digest",
    }
    record.update(overrides)
    return record


def _response(
    envelope: Envelope,
    *,
    record: dict[str, Any] | None = None,
    promise: dict[str, Any] | None = None,
    created: bool | None = None,
) -> ResponseEnvelope:
    data: dict[str, Any] = {
        "cancellation": record if record is not None else _record(envelope.data["id"]),
        "promise": promise if promise is not None else _promise(envelope.data["id"]),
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


async def test_cancel_request_encoding_and_result() -> None:
    async def handler(envelope: Envelope) -> ResponseEnvelope:
        return _response(envelope, created=True)

    network = RecordingNetwork(handler)
    result = await Cancellations(network).cancel(
        "run-1", "user", "stop", "alice", "cancel-1"
    )

    assert network.sent[0].kind == "cancel.request"
    assert network.sent[0].data == {
        "id": "run-1",
        "cancelId": "cancel-1",
        "reason": {"version": CANCEL_REASON_VERSION, "code": "user", "detail": "stop"},
        "requester": "alice",
    }
    assert result.created is True
    assert result.cancellation.cancel_id == "cancel-1"
    assert result.promise.state == "rejected_canceled"


async def test_cancel_response_without_created_is_retained() -> None:
    async def handler(envelope: Envelope) -> ResponseEnvelope:
        return _response(envelope)

    result = await Cancellations(RecordingNetwork(handler)).cancel(
        "run-1", "user", "stop", "alice", "cancel-1"
    )
    assert result.created is False


async def test_generated_cancel_id_is_reused_across_transport_retries() -> None:
    attempts = 0

    async def handler(envelope: Envelope) -> ResponseEnvelope:
        nonlocal attempts
        attempts += 1
        if attempts < 3:
            raise ServerError(503, envelope.kind, "unavailable")
        return _response(envelope, created=True)

    network = RecordingNetwork(handler)
    result = await Cancellations(network).cancel("run", "user")

    cancel_ids = [envelope.data["cancelId"] for envelope in network.sent]
    assert len(cancel_ids) == 3
    assert len(set(cancel_ids)) == 1
    assert cancel_ids[0]
    assert result.created is True


async def test_cancel_wire_vectors_match_request_encoder() -> None:
    fixture_path = (
        Path(__file__).resolve().parents[3]
        / "conformance"
        / "wire_vectors.json"
    )
    vectors = json.loads(fixture_path.read_text())["cancelVectors"]
    checked = 0
    for case in vectors:
        for step in case["steps"]:
            kind = step["kind"]
            if kind not in {
                "cancel.request",
                "cancel.get",
                "cancel.ack",
                "cancel.reconcile",
            }:
                continue
            if kind == "cancel.request" and step["data"]["reason"]["version"] != 1:
                continue

            async def handler(envelope: Envelope) -> ResponseEnvelope:
                return _response(envelope, created=True)

            network = RecordingNetwork(handler)
            client = Cancellations(network)
            data = step["data"]
            if kind == "cancel.request":
                await client.cancel(
                    data["id"],
                    data["reason"]["code"],
                    data["reason"].get("detail", ""),
                    data.get("requester"),
                    data["cancelId"],
                )
            elif kind == "cancel.get":
                await client.get(data["id"])
            elif kind == "cancel.reconcile":
                await client.reconcile(
                    data["id"], data["outcome"], data.get("evidence", "")
                )
            else:
                await client._ack(
                    data["id"],
                    data["pid"],
                    data["version"],
                    CancelEffect.model_validate(data["effect"]),
                    CancelCleanup.model_validate(data["cleanup"]),
                )

            assert network.sent[0].kind == kind
            assert network.sent[0].data == data
            checked += 1
    assert checked >= 10


@pytest.mark.parametrize(
    ("code", "kind", "error_type", "status"),
    [
        ("not_found", "cancel.get", CancellationNotFoundError, 404),
        (
            "unsupported_reason_version",
            "cancel.request",
            UnsupportedReasonVersionError,
            400,
        ),
        ("cancel_id_conflict", "cancel.request", CancelIdConflictError, 409),
        ("not_acquired", "cancel.ack", NotAcquiredError, 409),
        (
            "lease_holder_mismatch",
            "cancel.ack",
            LeaseHolderMismatchError,
            409,
        ),
        ("ack_conflict", "cancel.ack", AckConflictError, 409),
        (
            "reconcile_conflict",
            "cancel.reconcile",
            ReconcileConflictError,
            409,
        ),
    ],
)
async def test_cancel_refusals_have_typed_errors(
    code: str, kind: str, error_type: type[Exception], status: int
) -> None:
    record = _record()
    error = cancellation_error_from_reply(
        status,
        kind,
        {"code": code, "cancellation": record},
    )
    assert isinstance(error, error_type)
    assert error.status == status
    if code in {"cancel_id_conflict", "ack_conflict", "reconcile_conflict"}:
        assert isinstance(error.record, CancellationRecord)
        assert error.record.cancel_id == "cancel-1"


@pytest.mark.parametrize(
    ("code", "kind"),
    [
        ("not_found", "promise.create"),
        ("unsupported_reason_version", "cancel.ack"),
        ("cancel_id_conflict", "cancel.get"),
        ("not_acquired", "cancel.request"),
        ("lease_holder_mismatch", "cancel.request"),
        ("ack_conflict", "cancel.reconcile"),
        ("reconcile_conflict", "cancel.ack"),
        ("parent_canceled", "cancel.request"),
    ],
)
async def test_cancel_refusal_codes_are_scoped_to_their_operations(
    code: str, kind: str
) -> None:
    assert cancellation_error_from_reply(409, kind, {"code": code}) is None


async def test_conflict_error_fetches_retained_record_when_transport_omits_it() -> None:
    calls = 0

    async def handler(envelope: Envelope) -> ResponseEnvelope:
        nonlocal calls
        calls += 1
        if envelope.kind == "cancel.request":
            raise CancelIdConflictError(
                409, "cancel.request", {"code": "cancel_id_conflict"}
            )
        return _response(envelope)

    error = None
    try:
        await Cancellations(RecordingNetwork(handler)).cancel("run", "user")
    except CancelIdConflictError as exc:
        error = exc
    assert error is not None
    assert isinstance(error.record, CancellationRecord)
    assert error.record.cancel_id == "cancel-1"
    assert calls == 2


async def test_connect_transport_maps_cancel_refusals() -> None:
    class HttpClient:
        async def post(self, url: str, json: Any = None) -> httpx.Response:
            return httpx.Response(
                409,
                json={
                    "code": "already_exists",
                    "message": (
                        "cancel.request failed: cancel_id_conflict: "
                        "different intent"
                    ),
                },
            )

    network = ConnectNetwork(
        LocalNetwork(),  # type: ignore[arg-type]
        "http://engine.test",
        HttpClient(),  # type: ignore[arg-type]
    )
    envelope = Envelope(
        kind="cancel.request",
        head=Head(corrId="", version=VERSION),
        data={
            "id": "run",
            "cancelId": "cancel-1",
            "reason": {"version": 1, "code": "user", "detail": ""},
        },
    )
    with pytest.raises(CancelIdConflictError):
        await network.send(envelope)


async def test_connect_cancel_refusal_does_not_require_conflict_http_code() -> None:
    class HttpClient:
        async def post(self, url: str, json: Any = None) -> httpx.Response:
            return httpx.Response(
                404,
                json={
                    "code": "not_found",
                    "message": "cancel.get failed: not_found: missing",
                },
            )

    network = ConnectNetwork(
        LocalNetwork(),  # type: ignore[arg-type]
        "http://engine.test",
        HttpClient(),  # type: ignore[arg-type]
    )
    envelope = Envelope(
        kind="cancel.get",
        head=Head(corrId="", version=VERSION),
        data={"id": "run"},
    )
    with pytest.raises(CancellationNotFoundError):
        await network.send(envelope)


async def test_parent_canceled_refusal_names_parent_on_both_transports() -> None:
    error = cancellation_error_from_reply(
        409,
        "promise.create",
        {"code": "parent_canceled", "parent": "parent-run"},
        {"tags": {"workflow:parent": "parent-run"}},
    )
    assert isinstance(error, ParentCanceledError)
    assert error.parent == "parent-run"
    assert error.parent_id == "parent-run"

    nested = cancellation_error_from_reply(
        409,
        "task.create",
        {"code": "parent_canceled"},
        {
            "action": {
                "data": {
                    "id": "parent-run/0",
                    "tags": {"workflow:parent": "parent-run"},
                }
            }
        },
    )
    assert isinstance(nested, ParentCanceledError)
    assert nested.parent == "parent-run"

    class HttpClient:
        async def post(self, url: str, json: Any = None) -> httpx.Response:
            return httpx.Response(
                409,
                json={
                    "code": "already_exists",
                    "message": (
                        "promise.create failed: parent_canceled: "
                        "parent run is canceled"
                    ),
                },
            )

    network = ConnectNetwork(
        LocalNetwork(),  # type: ignore[arg-type]
        "http://engine.test",
        HttpClient(),  # type: ignore[arg-type]
    )
    envelope = Envelope(
        kind="promise.create",
        head=Head(corrId="", version=VERSION),
        data={
            "id": "parent-run/0",
            "tags": {"workflow:parent": "parent-run"},
        },
    )
    with pytest.raises(ParentCanceledError) as caught:
        await network.send(envelope)
    assert caught.value.parent == "parent-run"


async def test_connect_cancel_request_and_response_shapes() -> None:
    body = _build_http_body(
        "cancel.request",
        {
            "id": "run",
            "cancelId": "cancel-1",
            "reason": {"version": 1, "code": "user", "detail": "stop"},
            "requester": "alice",
        },
        "origin",
    )
    assert body == {
        "origin": "origin",
        "id": "run",
        "cancelId": "cancel-1",
        "reason": {"version": 1, "code": "user", "detail": "stop"},
        "requester": "alice",
    }

    response = _reconstruct_response(
        "cancel.request",
        "corr",
        {
            "cancellation": _record(),
            "promise": _promise(),
            "created": True,
        },
        {},
    )
    assert response.data["created"] is True
    assert response.data["cancellation"]["cancelId"] == "cancel-1"
    assert response.data["promise"]["state"] == "rejected_canceled"


async def test_local_network_cancel_is_typed_unsupported() -> None:
    async with Client.local(group="local-cancel") as client:
        with pytest.raises(UnsupportedLocalOperationError):
            await client.cancellations.cancel("run", "user")


async def test_context_exposes_sync_canceled_flag_and_event() -> None:
    state = CancellationState("run")
    ctx = Context("run", cancellation=state)
    assert ctx.canceled is False
    assert not ctx.cancellation_event.is_set()

    state.observe(parent_id="parent")

    assert ctx.canceled is True
    assert ctx.is_canceled is True
    assert ctx.cancellation_event.is_set()
    assert ctx.cancellation_parent == "parent"


async def test_every_durable_context_operation_fails_after_observation() -> None:
    state = CancellationState("run")
    state.observe()
    ctx = Context("run", cancellation=state)

    operations = [
        lambda: ctx.step(lambda: None),
        lambda: ctx.lfi.run(lambda: None),
        lambda: ctx.lfc.run("remote"),
        lambda: ctx.sleep(1),
        lambda: ctx.external("approval"),
        lambda: ctx.signal_bind("inbox", 1),
        lambda: ctx.signal_receive("inbox", "signal"),
        lambda: ctx.race(ctx.sleep(1)),
        lambda: ctx.wait_for(ctx.external("approval"), 1),
        lambda: ctx.detached(lambda: None),
        lambda: ctx.version("change", 1),
        lambda: ctx.now(),
        lambda: ctx.random(),
        lambda: ctx.uuid(),
    ]
    for operation in operations:
        with pytest.raises(RunCanceledError):
            operation()

    with pytest.raises(RunCanceledError):
        ctx.step(lambda: None)
    with pytest.raises(RunCanceledError):
        ctx.sleep(1)


async def test_canceled_context_does_not_write_to_the_engine() -> None:
    async def handler(envelope: Envelope) -> ResponseEnvelope:
        raise AssertionError("canceled context must not send a request")

    network = RecordingNetwork(handler)
    state = CancellationState("run")
    state.observe()
    engine = CoroutineEngine(
        network=network,
        codec=JsonCodec(),
        registry={},
        task_id="run",
        pid="pid",
        cancellation=state,
    )
    with pytest.raises(RunCanceledError):
        await engine._dispatch_effect(SleepEffect(child_id="run/0", duration=0))
    assert network.sent == []


@pytest.mark.parametrize(
    "child_behavior", ["returns", "raises", "typed_error", "value_error"]
)
async def test_inline_child_does_not_write_after_cancellation_observation(
    child_behavior: str,
) -> None:
    async def handler(envelope: Envelope) -> ResponseEnvelope:
        raise AssertionError("canceled inline child must not write")

    state = CancellationState("root")

    def child(ctx: Context) -> str:
        if child_behavior != "typed_error":
            state.observe()
        if child_behavior == "raises":
            ctx.sleep(1)
        if child_behavior == "typed_error":
            raise RunCanceledError("root/0")
        if child_behavior == "value_error":
            raise ValueError("child failed")
        return "done"

    network = RecordingNetwork(handler)
    engine = CoroutineEngine(
        network=network,
        codec=JsonCodec(),
        registry={},
        task_id="root",
        pid="pid",
        cancellation=state,
    )

    expected_error = (
        ValueError if child_behavior == "value_error" else RunCanceledError
    )
    with pytest.raises(expected_error):
        await engine._execute_local(
            LfiEffect(
                child_id="root/0",
                fn=child,
                args=(),
                kwargs={},
                version=None,
            ),
            "root/0",
        )
    assert network.sent == []


async def test_cleanup_timeout_defaults_and_rejects_invalid_bounds() -> None:
    assert Worker(LocalNetwork(), "group", "pid").cleanup_timeout == 10.0
    for value in (True, -1, float("inf"), float("nan"), "1", None):
        with pytest.raises(ValueError):
            Worker(LocalNetwork(), "group", "pid", cleanup_timeout=value)


async def test_second_cleanup_hook_registration_is_refused() -> None:
    state = CancellationState("run")
    state.register_cleanup_hook(lambda: None)
    with pytest.raises(CleanupHookAlreadyRegisteredError):
        state.register_cleanup_hook(lambda: None)


async def test_context_cleanup_hook_may_accept_context() -> None:
    state = CancellationState("run")
    ctx = Context("run", cancellation=state)
    seen: list[str] = []

    def hook(hook_ctx: Context) -> None:
        seen.append(hook_ctx.corr_id)

    ctx.on_cancel(hook)
    registered = state.cleanup_hook
    assert registered is not None
    registered()
    assert seen == ["run"]


async def test_cleanup_hook_outcomes_and_bound() -> None:
    # Hooks that finish get a generous bound so a loaded machine cannot turn
    # them into timeouts; only the slow hook runs against the short bound.
    worker = Worker(LocalNetwork(), "group", "pid", cleanup_timeout=30)
    bounded = Worker(LocalNetwork(), "group", "pid", cleanup_timeout=0.01)

    completed = CancellationState("completed")
    completed.register_cleanup_hook(
        lambda: CleanupEffect(certainty="completed", evidence="receipt-1")
    )
    outcome, effect = await worker._run_cleanup_hook(completed)
    assert outcome == "completed"
    assert effect.certainty == "completed"
    assert effect.evidence == "receipt-1"

    mapped = CancellationState("mapped")
    mapped.register_cleanup_hook(
        lambda: {"certainty": "none", "evidence": "nothing to undo"}
    )
    outcome, effect = await worker._run_cleanup_hook(mapped)
    assert outcome == "completed"
    assert effect.certainty == "none"
    assert effect.evidence == "nothing to undo"

    failed = CancellationState("failed")

    def fail_hook() -> None:
        raise RuntimeError("cleanup failed")

    failed.register_cleanup_hook(fail_hook)
    outcome, effect = await worker._run_cleanup_hook(failed)
    assert outcome == "failed"
    assert effect.certainty == "unknown"

    timed_out = CancellationState("timed-out")

    async def slow_hook() -> None:
        await asyncio.sleep(1)

    timed_out.register_cleanup_hook(slow_hook)
    outcome, effect = await bounded._run_cleanup_hook(timed_out)
    assert outcome == "timed_out"
    assert effect.certainty == "unknown"

    skipped = CancellationState("skipped")
    outcome, effect = await worker._run_cleanup_hook(skipped)
    assert outcome == "skipped"
    assert effect.certainty == "unknown"
    assert "could not determine" in (effect.evidence or "")


async def test_cleanup_hook_bound_is_not_extended_by_cancellation_suppression() -> None:
    worker = Worker(LocalNetwork(), "group", "pid", cleanup_timeout=0.01)
    release = asyncio.Event()
    cancel_seen = asyncio.Event()

    async def stubborn_hook() -> CleanupEffect:
        try:
            await asyncio.sleep(10)
        except asyncio.CancelledError:
            cancel_seen.set()
            await release.wait()
            return CleanupEffect(certainty="completed", evidence="too late")
        raise AssertionError("unreachable")

    state = CancellationState("run")
    state.register_cleanup_hook(stubborn_hook)
    cleanup = asyncio.create_task(worker._run_cleanup_hook(state))
    await asyncio.sleep(0.05)
    try:
        assert cleanup.done()
    finally:
        release.set()
    outcome, effect = await cleanup
    assert outcome == "timed_out"
    assert effect.certainty == "unknown"
    assert cancel_seen.is_set()


async def test_cleanup_hook_returned_error_invalid_effect_and_none() -> None:
    worker = Worker(LocalNetwork(), "group", "pid")

    returned_error = CancellationState("returned-error")
    returned_error.register_cleanup_hook(lambda: RuntimeError("cleanup failed"))
    outcome, effect = await worker._run_cleanup_hook(returned_error)
    assert outcome == "failed"
    assert effect.certainty == "unknown"

    invalid_effect = CancellationState("invalid-effect")
    invalid_effect.register_cleanup_hook(lambda: {"certainty": "invented"})
    outcome, effect = await worker._run_cleanup_hook(invalid_effect)
    assert outcome == "failed"
    assert effect.certainty == "unknown"

    timeout_error = CancellationState("timeout-error")

    def raise_timeout() -> None:
        raise TimeoutError("hook failed")

    timeout_error.register_cleanup_hook(raise_timeout)
    outcome, effect = await worker._run_cleanup_hook(timeout_error)
    assert outcome == "failed"
    assert effect.certainty == "unknown"

    no_effect = CancellationState("no-effect")
    no_effect.register_cleanup_hook(lambda: None)
    outcome, effect = await worker._run_cleanup_hook(no_effect)
    assert outcome == "completed"
    assert effect.certainty == "unknown"


async def test_cleanup_hook_raised_cancellation_is_failed_and_acknowledged() -> None:
    async def cancel_hook() -> None:
        raise asyncio.CancelledError

    state = CancellationState("run")
    state.register_cleanup_hook(cancel_hook)
    outcome, effect = await Worker(
        LocalNetwork(), "group", "pid"
    )._run_cleanup_hook(state)
    assert outcome == "failed"
    assert effect.certainty == "unknown"


async def test_cleanup_task_external_cancellation_propagates() -> None:
    worker = Worker(LocalNetwork(), "group", "pid", cleanup_timeout=10)
    started = asyncio.Event()
    release = asyncio.Event()
    cancel_seen = asyncio.Event()

    async def blocking_hook() -> None:
        started.set()
        try:
            await release.wait()
        except asyncio.CancelledError:
            cancel_seen.set()
            raise

    state = CancellationState("run")
    state.register_cleanup_hook(blocking_hook)
    cleanup = asyncio.create_task(worker._run_cleanup_hook(state))
    await asyncio.wait_for(started.wait(), timeout=HANG_DEADLINE)
    cleanup.cancel()
    with pytest.raises(asyncio.CancelledError):
        await cleanup
    assert cancel_seen.is_set()


async def test_timed_out_cleanup_task_exceptions_are_consumed() -> None:
    loop = asyncio.get_running_loop()
    previous_handler = loop.get_exception_handler()
    contexts: list[dict[str, Any]] = []
    loop.set_exception_handler(lambda loop, context: contexts.append(context))
    try:
        worker = Worker(LocalNetwork(), "group", "pid", cleanup_timeout=0.01)
        release = asyncio.Event()

        async def stubborn_hook() -> None:
            try:
                await asyncio.sleep(10)
            except asyncio.CancelledError:
                await release.wait()
                raise RuntimeError("late cleanup failure")

        state = CancellationState("run")
        state.register_cleanup_hook(stubborn_hook)
        outcome, effect = await worker._run_cleanup_hook(state)
        assert outcome == "timed_out"
        assert effect.certainty == "unknown"

        release.set()
        for _ in range(3):
            await asyncio.sleep(0)
        gc.collect()
        await asyncio.sleep(0)
        assert contexts == []
    finally:
        loop.set_exception_handler(previous_handler)


async def test_ack_retries_identical_body_and_is_sent_once() -> None:
    attempts = 0

    async def handler(envelope: Envelope) -> ResponseEnvelope:
        nonlocal attempts
        attempts += 1
        if attempts == 1:
            raise ServerError(503, envelope.kind, "unavailable")
        return _response(envelope)

    network = RecordingNetwork(handler)
    worker = Worker(network, "group", "pid")
    state = CancellationState("run")
    hook_calls = 0

    def hook() -> CleanupEffect:
        nonlocal hook_calls
        hook_calls += 1
        return CleanupEffect(certainty="none")

    state.register_cleanup_hook(hook)
    await worker._cleanup_and_ack("run", 2, state)
    await worker._cleanup_and_ack("run", 2, state)

    assert hook_calls == 1
    ack_envelopes = [env for env in network.sent if env.kind == "cancel.ack"]
    assert len(ack_envelopes) == 2
    assert ack_envelopes[0].data == ack_envelopes[1].data
    assert ack_envelopes[0].data == {
        "id": "run",
        "pid": "pid",
        "version": 2,
        "effect": {"certainty": "none"},
        "cleanup": {"outcome": "completed"},
    }


async def test_ack_transport_retries_are_bounded() -> None:
    async def unavailable(envelope: Envelope) -> ResponseEnvelope:
        raise ServerError(503, envelope.kind, "unavailable")

    network = RecordingNetwork(unavailable)
    await Worker(network, "group", "pid")._cleanup_and_ack(
        "run", 2, CancellationState("run")
    )

    ack_envelopes = [env for env in network.sent if env.kind == "cancel.ack"]
    assert len(ack_envelopes) == 3
    assert all(env.data == ack_envelopes[0].data for env in ack_envelopes)


async def test_late_discovery_requires_matching_worker_lease() -> None:
    async def matching(envelope: Envelope) -> ResponseEnvelope:
        return _response(
            envelope,
            record=_record(
                lease={"pid": "pid", "version": 3},
                stage="worker_observed",
            ),
        )

    worker = Worker(RecordingNetwork(matching), "group", "pid")
    state = CancellationState("run")
    assert await worker._discover_late_cancellation("run", 3, state) is True
    assert state.canceled is True
    assert isinstance(state.record, CancellationRecord)

    async def other_worker(envelope: Envelope) -> ResponseEnvelope:
        return _response(
            envelope,
            record=_record(lease={"pid": "other", "version": 3}),
        )

    other_state = CancellationState("run")
    assert (
        await Worker(
            RecordingNetwork(other_worker), "group", "pid"
        )._discover_late_cancellation("run", 3, other_state)
        is False
    )
    assert other_state.canceled is False

    async def other_version(envelope: Envelope) -> ResponseEnvelope:
        return _response(
            envelope,
            record=_record(lease={"pid": "pid", "version": 4}),
        )

    version_state = CancellationState("run")
    assert (
        await Worker(
            RecordingNetwork(other_version), "group", "pid"
        )._discover_late_cancellation("run", 3, version_state)
        is False
    )
    assert version_state.canceled is False


async def test_late_discovery_ignores_other_winners_and_missing_leases() -> None:
    async def completed(envelope: Envelope) -> ResponseEnvelope:
        return _response(
            envelope,
            record=_record(
                winner="completed_before_cancel",
                lease={"pid": "pid", "version": 3},
            ),
        )

    completed_state = CancellationState("run")
    assert (
        await Worker(
            RecordingNetwork(completed), "group", "pid"
        )._discover_late_cancellation("run", 3, completed_state)
        is False
    )
    assert completed_state.canceled is False

    async def missing_lease(envelope: Envelope) -> ResponseEnvelope:
        return _response(envelope, record=_record(lease=None))

    missing_state = CancellationState("run")
    assert (
        await Worker(
            RecordingNetwork(missing_lease), "group", "pid"
        )._discover_late_cancellation("run", 3, missing_state)
        is False
    )
    assert missing_state.canceled is False


async def test_late_discovery_reads_at_most_once_per_delivery() -> None:
    calls = 0

    async def completed(envelope: Envelope) -> ResponseEnvelope:
        nonlocal calls
        calls += 1
        return _response(
            envelope,
            record=_record(
                winner="completed_before_cancel",
                lease={"pid": "pid", "version": 3},
            ),
        )

    state = CancellationState("run")
    worker = Worker(RecordingNetwork(completed), "group", "pid")
    assert await worker._discover_late_cancellation("run", 3, state) is False
    assert await worker._discover_late_cancellation("run", 3, state) is False
    assert calls == 1

    async def unexpected(envelope: Envelope) -> ResponseEnvelope:
        raise AssertionError("already observed cancellation must not be read")

    observed = CancellationState("run")
    observed.observe()
    assert (
        await Worker(
            RecordingNetwork(unexpected), "group", "pid"
        )._discover_late_cancellation("run", 3, observed)
        is True
    )


async def test_late_discovery_not_found_keeps_lease_loss_behavior() -> None:
    async def missing(envelope: Envelope) -> ResponseEnvelope:
        raise ServerError(404, "cancel.get", "not found")

    state = CancellationState("run")
    assert (
        await Worker(
            RecordingNetwork(missing), "group", "pid"
        )._discover_late_cancellation("run", 1, state)
        is False
    )
    assert state.canceled is False


async def test_heartbeat_notice_observation_requires_this_worker_lease() -> None:
    worker = Worker(LocalNetwork(), "group", "pid")
    state = CancellationState("run")
    notice = CancellationNotice.model_validate(
        {
            "id": "run",
            "cancelId": "cancel-1",
            "stage": "worker_observed",
            "reason": {"version": 1, "code": "user", "detail": ""},
            "lease": {"pid": "pid", "version": 2},
            "effect": {"certainty": "none"},
            "acceptedAt": 1,
        }
    )
    await worker._observe_heartbeat_notices([notice.model_dump()], "run", 2, state)
    assert state.canceled is True

    for field, value, task_id, version in (
        ("id", "other", "run", 2),
        ("lease", None, "run", 2),
        ("lease", {"pid": "other", "version": 2}, "run", 2),
        ("lease", {"pid": "pid", "version": 3}, "run", 2),
        ("id", "run", "other", 2),
    ):
        payload = notice.model_dump()
        payload[field] = value
        rejected = CancellationState("run")
        await worker._observe_heartbeat_notices(
            [payload], task_id, version, rejected
        )
        assert rejected.canceled is False


async def test_heartbeat_loop_delivers_cancellation_notices() -> None:
    notice = {
        "id": "run",
        "cancelId": "cancel-1",
        "stage": "worker_observed",
        "reason": {"version": 1, "code": "user", "detail": ""},
        "lease": {"pid": "pid", "version": 1},
        "effect": {"certainty": "none"},
        "acceptedAt": 1,
    }

    async def handler(envelope: Envelope) -> ResponseEnvelope:
        return ResponseEnvelope(
            kind=envelope.kind,
            head=ResponseHead(corrId="corr", status=200, version=VERSION),
            data={"cancellations": [notice]},
        )

    network = RecordingNetwork(handler)
    seen: list[Any] = []
    task = asyncio.create_task(
        _heartbeat_loop(
            network,
            "pid",
            "run",
            1,
            40,
            on_cancellations=seen.append,
        )
    )
    await asyncio.sleep(0.06)
    task.cancel()
    try:
        await task
    except asyncio.CancelledError:
        pass
    assert seen and seen[0][0]["cancelId"] == "cancel-1"


async def test_heartbeat_loop_awaits_async_cancellation_callback() -> None:
    notice = {
        "id": "run",
        "cancelId": "cancel-1",
        "stage": "worker_observed",
        "reason": {"version": 1, "code": "user", "detail": ""},
        "lease": {"pid": "pid", "version": 1},
        "effect": {"certainty": "none"},
        "acceptedAt": 1,
    }

    async def handler(envelope: Envelope) -> ResponseEnvelope:
        return ResponseEnvelope(
            kind=envelope.kind,
            head=ResponseHead(corrId="corr", status=200, version=VERSION),
            data={"cancellations": [notice]},
        )

    observed = asyncio.Event()

    async def on_cancellations(notices: Any) -> None:
        await asyncio.sleep(0)
        assert notices[0]["cancelId"] == "cancel-1"
        observed.set()

    task = asyncio.create_task(
        _heartbeat_loop(
            RecordingNetwork(handler),
            "pid",
            "run",
            1,
            20,
            on_cancellations=on_cancellations,
        )
    )
    await asyncio.wait_for(observed.wait(), timeout=HANG_DEADLINE)
    task.cancel()
    try:
        await task
    except asyncio.CancelledError:
        pass


async def test_parent_canceled_refusal_marks_engine_observation() -> None:
    async def handler(envelope: Envelope) -> ResponseEnvelope:
        raise ParentCanceledError(
            "parent",
            409,
            "promise.create",
            {"code": "parent_canceled", "parent": "parent"},
        )

    state = CancellationState("child")
    engine = CoroutineEngine(
        network=RecordingNetwork(handler),
        codec=JsonCodec(),
        registry={},
        task_id="child",
        pid="pid",
        cancellation=state,
    )
    with pytest.raises(ParentCanceledError):
        await engine._dispatch_effect(
            LfiEffect(
                child_id="child/0",
                fn=lambda: None,
                args=(),
                kwargs={},
                version=None,
            )
        )
    assert state.canceled is True
    assert state.parent_id == "parent"


async def test_version_marker_parent_refusal_marks_engine_observation() -> None:
    async def handler(envelope: Envelope) -> ResponseEnvelope:
        if envelope.kind == "promise.get":
            raise ServerError(404, "promise.get", "not found")
        raise ParentCanceledError(
            "parent",
            409,
            "promise.create",
            {"code": "parent_canceled", "parent": "parent"},
        )

    state = CancellationState("child")
    engine = CoroutineEngine(
        network=RecordingNetwork(handler),
        codec=JsonCodec(),
        registry={},
        task_id="child",
        pid="pid",
        cancellation=state,
    )
    with pytest.raises(ParentCanceledError):
        await engine._dispatch_effect(
            VersionEffect(
                marker_id="child/version/change",
                change_id="change",
                latest=1,
                position=0,
            )
        )
    assert state.canceled is True
    assert state.parent_id == "parent"


async def test_worker_marker_parent_refusal_marks_engine_observation() -> None:
    worker = Worker(LocalNetwork(), "group", "pid")

    async def refuse_marker(task_id: str, index: int) -> str:
        raise ParentCanceledError(
            "parent",
            409,
            "promise.create",
            {"code": "parent_canceled", "parent": "parent"},
        )

    worker._open_marker = refuse_marker  # type: ignore[method-assign]
    state = CancellationState("child")
    await worker._execute_attempt(
        "child",
        1,
        lambda ctx: None,
        (),
        {},
        DEFAULT_RETRY,
        next_marker=0,
        cancellation=state,
    )
    assert state.canceled is True
    assert state.parent_id == "parent"


async def test_inflight_marker_parent_refusal_is_not_wrapped() -> None:
    async def handler(envelope: Envelope) -> ResponseEnvelope:
        raise ParentCanceledError(
            "parent",
            409,
            "promise.create",
            {"code": "parent_canceled", "parent": "parent"},
        )

    worker = Worker(RecordingNetwork(handler), "group", "pid")
    with pytest.raises(ParentCanceledError):
        await worker._open_marker("child", 0)


async def test_child_creation_paths_carry_parent_and_detached_scope_tags() -> None:
    detached_ids: list[str] = []

    def leaf(ctx: Context) -> int:
        return 7

    def root(ctx: Context) -> Any:
        yield ctx.step(leaf)
        yield ctx.sleep(0)
        yield ctx.now()
        yield ctx.random()
        yield ctx.uuid()
        yield ctx.version("change", 1)
        detached_ids.append((yield ctx.detached(leaf)))
        yield ctx.race(ctx.step(leaf), ctx.sleep(1))
        return "done"

    async with Client.local(group="tag-audit", pid="pid") as client:
        worker = client.worker()
        worker.register("leaf", leaf)
        worker.register("root", root)
        await client.promises.create(
            "root",
            param={"func": "root", "args": [], "kwargs": {}},
            tags={"workflow:fn": "root", "workflow:target": client.worker_address},
        )
        await worker._execute_task("root", 0)

        network = client._network
        assert isinstance(network, LocalNetwork)
        assert detached_ids
        detached_id = detached_ids[0]
        assert network._promises[detached_id]["tags"]["workflow:scope"] == "global"
        assert "workflow:parent" not in network._promises[detached_id]["tags"]

        for promise_id, promise in network._promises.items():
            if promise_id == "root" or promise_id == detached_id:
                continue
            tags = promise["tags"]
            if promise_id.startswith("root/version/"):
                assert "workflow:parent" not in tags
                continue
            assert tags.get("workflow:parent") == "root", (
                promise_id,
                tags,
            )


async def test_lfc_and_inflight_marker_tag_paths() -> None:
    network = LocalNetwork()
    engine = CoroutineEngine(
        network=network,
        codec=JsonCodec(),
        registry={},
        task_id="root",
        pid="pid",
        worker_target="nats://workers",
    )

    async def noop(*args: Any, **kwargs: Any) -> None:
        return None

    engine._suspend_on = noop  # type: ignore[method-assign]
    engine._poll_until_settled = noop  # type: ignore[method-assign]
    await engine._dispatch_invoke(
        LfcEffect(
            child_id="root/0",
            fn="remote",
            args=(),
            kwargs={},
            version=None,
        ),
        None,
        CallIdentity.function("remote"),
        "remote",
    )
    assert network._promises["root/0"]["tags"]["workflow:parent"] == "root"
    assert network._promises["root/0"]["tags"]["workflow:target"] == "nats://workers"

    worker = Worker(network, "group", "pid")
    marker_id = await worker._open_marker("root", 0)
    assert network._promises[marker_id]["tags"] == {"workflow:marker": "inflight"}

    await engine._dispatch_external(
        ExternalWaitEffect(
            wait_id=ExternalWaitId.parse("approval-1"),
            timeout_at=EXTERNAL_WAIT_TIMEOUT_AT,
        )
    )
    assert "workflow:parent" not in network._promises["approval-1"]["tags"]


def _ok_response(envelope: Envelope) -> ResponseEnvelope:
    return ResponseEnvelope(
        kind=envelope.kind,
        head=ResponseHead(corrId="corr", status=200, version=VERSION),
        data={},
    )


def _late_cancellation_network(refused_kind: str) -> RecordingNetwork:
    async def handler(envelope: Envelope) -> ResponseEnvelope:
        if envelope.kind == refused_kind:
            raise ServerError(409, envelope.kind, {"code": "version_mismatch"})
        if envelope.kind == "cancel.get":
            return _response(
                envelope,
                record=_record(
                    lease={"pid": "pid", "version": 1},
                    stage="worker_observed",
                ),
            )
        return _ok_response(envelope)

    return RecordingNetwork(handler)


async def test_observe_is_one_shot_and_fires_callback_once() -> None:
    calls = 0

    def on_observe() -> None:
        nonlocal calls
        calls += 1

    state = CancellationState("run", on_observe=on_observe)
    assert state.observe() is True
    assert state.observe() is False
    assert state.canceled is True
    assert calls == 1


async def test_plain_server_error_from_custom_network_is_typed() -> None:
    async def handler(envelope: Envelope) -> ResponseEnvelope:
        if envelope.kind == "cancel.request":
            raise ServerError(
                409,
                envelope.kind,
                {"code": "cancel_id_conflict", "cancellation": _record()},
            )
        return _response(envelope)

    network = RecordingNetwork(handler)
    with pytest.raises(CancelIdConflictError) as info:
        await Cancellations(network).cancel("run", "user", cancel_id="cancel-2")
    assert isinstance(info.value.record, CancellationRecord)
    assert info.value.record.cancel_id == "cancel-1"
    assert [envelope.kind for envelope in network.sent] == ["cancel.request"]


async def test_generated_cancel_ids_differ_between_calls() -> None:
    async def handler(envelope: Envelope) -> ResponseEnvelope:
        return _response(envelope, created=True)

    network = RecordingNetwork(handler)
    cancellations = Cancellations(network)
    await cancellations.cancel("run-1", "user")
    await cancellations.cancel("run-2", "user")

    cancel_ids = [envelope.data["cancelId"] for envelope in network.sent]
    assert len(cancel_ids) == 2
    assert cancel_ids[0] != cancel_ids[1]
    assert all(re.fullmatch(r"[0-9a-f]{32}", cancel_id) for cancel_id in cancel_ids)


async def test_handler_returning_after_observation_does_not_fulfill() -> None:
    async def handler(envelope: Envelope) -> ResponseEnvelope:
        return _ok_response(envelope)

    network = RecordingNetwork(handler)
    worker = Worker(network, "group", "pid")
    state = CancellationState("run")

    def fn(ctx: Context) -> str:
        state.observe()
        return "done"

    await worker._execute_attempt(
        "run", 1, fn, (), {}, DEFAULT_RETRY, cancellation=state
    )
    assert state.canceled is True
    assert [envelope.kind for envelope in network.sent] == []


async def test_observed_cancellation_blocks_settlement_requests() -> None:
    async def handler(envelope: Envelope) -> ResponseEnvelope:
        return _ok_response(envelope)

    network = RecordingNetwork(handler)
    worker = Worker(network, "group", "pid")
    state = CancellationState("run")
    state.observe()

    assert (
        await worker._fulfill_resolve("run", 1, "done", cancellation=state) is False
    )
    assert (
        await worker._fulfill_reject("run", 1, "boom", cancellation=state) is False
    )
    await worker._release_task("run", 1, cancellation=state)
    assert network.sent == []


async def test_refused_fulfill_discovers_late_cancellation() -> None:
    network = _late_cancellation_network("task.fulfill")
    worker = Worker(network, "group", "pid")
    state = CancellationState("run")
    ownership_lost = asyncio.Event()

    assert (
        await worker._fulfill_resolve(
            "run", 1, "done", ownership_lost=ownership_lost, cancellation=state
        )
        is False
    )
    assert state.canceled is True
    assert isinstance(state.record, CancellationRecord)
    assert ownership_lost.is_set() is False
    assert [envelope.kind for envelope in network.sent] == ["task.fulfill", "cancel.get"]


async def test_refused_release_discovers_late_cancellation() -> None:
    network = _late_cancellation_network("task.release")
    worker = Worker(network, "group", "pid")
    state = CancellationState("run")
    ownership_lost = asyncio.Event()

    await worker._release_task(
        "run", 1, ownership_lost=ownership_lost, cancellation=state
    )
    assert state.canceled is True
    assert ownership_lost.is_set() is False
    assert [envelope.kind for envelope in network.sent] == ["task.release", "cancel.get"]


async def test_refused_suspend_discovers_late_cancellation() -> None:
    network = _late_cancellation_network("task.suspend")
    worker = Worker(network, "group", "pid")
    state = CancellationState("run")
    ownership_lost = asyncio.Event()

    def fn(ctx: Context) -> None:
        raise SuspendRefusedError("run", 409)

    await worker._execute_attempt(
        "run",
        1,
        fn,
        (),
        {},
        DEFAULT_RETRY,
        ownership_lost=ownership_lost,
        cancellation=state,
    )
    assert state.canceled is True
    assert ownership_lost.is_set() is False
    assert [envelope.kind for envelope in network.sent] == ["cancel.get"]
