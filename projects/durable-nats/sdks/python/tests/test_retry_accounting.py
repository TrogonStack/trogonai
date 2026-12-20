"""Run-wide application retry accounting and its worker-local fallback."""

from __future__ import annotations

import asyncio
import json
import time
from typing import Any

import pytest

from durable_nats_sdk.codec import JsonCodec
from durable_nats_sdk.context import Context
from durable_nats_sdk.durable import _make_envelope, _promise_get
from durable_nats_sdk.errors import (
    RETRY_POLICY_MISMATCH_CODE,
    EffectInterruptedError,
    RetryPolicyMismatchError,
)
from durable_nats_sdk.journal import ERROR_HEADER
from durable_nats_sdk.local_network import LocalNetwork, ManualClock
from durable_nats_sdk.network import (
    ServerError,
    is_retry_policy_mismatch,
    retry_policy_mismatch_ids,
    worker_address,
)
from durable_nats_sdk.retry import (
    ExponentialRetry,
    FailedAttempts,
    NeverRetry,
    classify_retry_failure,
    retry_after_ms,
    retry_policy_id,
)
from durable_nats_sdk.wire import (
    RETRY_ACCOUNTING_CAPABILITY,
    Task,
    TaskReleaseData,
    TaskRetryDecision,
)
from durable_nats_sdk.worker import _RETRY_SCOPE_CAPACITY, Worker
from tests._timeouts import HANG_DEADLINE

pytestmark = pytest.mark.asyncio


def _make_task(
    network: LocalNetwork,
    task_id: str,
    func_name: str = "fn",
    *,
    group: str | None = None,
) -> None:
    codec = JsonCodec()
    param = codec.encode({"func": func_name, "args": [], "kwargs": {}})
    now = int(time.time() * 1000)
    tags = {"workflow:target": worker_address(group)} if group else {}
    network._promises[task_id] = {
        "id": task_id,
        "state": "pending",
        "param": {"data": param.data},
        "value": {},
        "tags": tags,
        "timeoutAt": now + 3_600_000,
        "createdAt": now,
    }
    network._tasks[task_id] = {
        "id": task_id,
        "state": "pending",
        "version": 0,
        "resumes": [],
        "ttl": 30_000,
        "pid": None,
    }


async def _acquire(
    network: LocalNetwork, task_id: str, version: int, pid: str = "worker-a"
) -> dict[str, Any]:
    response = await network.send(
        _make_envelope(
            "task.acquire",
            {"id": task_id, "version": version, "pid": pid, "ttl": 30_000},
        )
    )
    return response.data["task"]


async def _release(
    network: LocalNetwork,
    task_id: str,
    version: int,
    retry: dict[str, Any] | None = None,
) -> dict[str, Any]:
    data: dict[str, Any] = {"id": task_id, "version": version}
    if retry is not None:
        data["retry"] = retry
    response = await network.send(_make_envelope("task.release", data))
    return response.data["task"]


def _policy_id(policy: Any) -> str:
    return retry_policy_id(policy)


class TestRetryPolicyIdentity:
    def test_builtin_ids_are_stable_and_change_with_configuration(self) -> None:
        policy = ExponentialRetry(
            max_attempts=3,
            base_delay_ms=100,
            max_delay_ms=1_000,
            multiplier=2,
            jitter=False,
        )
        same = ExponentialRetry(
            max_attempts=3,
            base_delay_ms=100,
            max_delay_ms=1_000,
            multiplier=2,
            jitter=False,
        )

        assert _policy_id(policy) == _policy_id(same)
        assert _policy_id(NeverRetry()) == "never"
        for changed in (
            ExponentialRetry(max_attempts=4, base_delay_ms=100, max_delay_ms=1_000, multiplier=2, jitter=False),
            ExponentialRetry(max_attempts=3, base_delay_ms=101, max_delay_ms=1_000, multiplier=2, jitter=False),
            ExponentialRetry(max_attempts=3, base_delay_ms=100, max_delay_ms=1_001, multiplier=2, jitter=False),
            ExponentialRetry(max_attempts=3, base_delay_ms=100, max_delay_ms=1_000, multiplier=3, jitter=False),
            ExponentialRetry(max_attempts=3, base_delay_ms=100, max_delay_ms=1_000, multiplier=2, jitter=True),
        ):
            assert _policy_id(policy) != _policy_id(changed)

    def test_custom_policy_can_supply_an_id_and_rejects_invalid_ids(self) -> None:
        class Custom:
            def __init__(self, policy_id: str | None = None, limit: int = 2) -> None:
                if policy_id is not None:
                    self.policy_id = policy_id
                self.limit = limit

            def next(self, attempt: int) -> float | None:
                return 0.0 if attempt < self.limit else None

        assert _policy_id(Custom(limit=2)) == _policy_id(Custom(limit=2))
        assert _policy_id(Custom(limit=2)) != _policy_id(Custom(limit=3))
        assert _policy_id(Custom(policy_id="charge-v2")) == "charge-v2"

        for invalid in ("", "x" * 257, "bad\x00id"):
            with pytest.raises(ValueError):
                _policy_id(Custom(policy_id=invalid))


class TestRetryFailureMapping:
    def test_maps_sdk_failures_to_engine_classes(self) -> None:
        assert classify_retry_failure(RuntimeError("boom")) == "business"
        assert classify_retry_failure(TimeoutError("slow")) == "timeout"
        assert classify_retry_failure(ConnectionError("down")) == "infrastructure"
        assert (
            classify_retry_failure(EffectInterruptedError("child"))
            == "unknown_provider_outcome"
        )

    @pytest.mark.parametrize(
        ("seconds", "expected"),
        [
            (0.0, 0),
            (-1.0, 0),
            (float("nan"), 0),
            (0.0019, 1),
            (1.9, 1_900),
            (float("inf"), 31_536_000_000),
            (31_536_000.0, 31_536_000_000),
            (31_536_001.0, 31_536_000_000),
        ],
    )
    def test_retry_after_is_a_bounded_whole_millisecond_delay(
        self, seconds: float, expected: int
    ) -> None:
        assert retry_after_ms(seconds) == expected


class TestRetryDecisionWire:
    @pytest.mark.parametrize(
        "retry",
        [
            {"policyId": "", "failureClass": "business", "retryAfter": 0},
            {"policyId": "p", "failureClass": "made_up", "retryAfter": 0},
            {"policyId": "p", "failureClass": "business", "retryAfter": -1},
            {"policyId": "p", "failureClass": "business", "retryAfter": "1"},
            {"policyId": "p", "failureClass": "business", "retryAfter": True},
            {"policyId": "p", "failureClass": "business"},
            {"policyId": "p", "failureClass": "business", "retryAfter": 31_536_000_001},
            {"policyId": "p" * 257, "failureClass": "business", "retryAfter": 0},
        ],
    )
    def test_malformed_decisions_are_rejected(self, retry: dict[str, Any]) -> None:
        with pytest.raises(ValueError):
            TaskRetryDecision.model_validate(retry)

    def test_release_encodes_the_decision(self) -> None:
        release = TaskReleaseData(
            id="t",
            version=1,
            retry=TaskRetryDecision(
                policy_id="p", failure_class="business", retry_after=5
            ),
        )

        assert release.model_dump_wire() == {
            "id": "t",
            "version": 1,
            "retry": {
                "policyId": "p",
                "failureClass": "business",
                "retryAfter": 5,
            },
        }
        assert TaskReleaseData(id="t", version=1).model_dump_wire() == {
            "id": "t",
            "version": 1,
        }

    @pytest.mark.parametrize(
        ("field", "value"),
        [
            ("attemptCount", "2"),
            ("attemptCount", -1),
            ("policyId", ""),
            ("failureClass", "made_up"),
            ("nextRetryAt", "soon"),
            ("nextRetryAt", "2"),
        ],
    )
    def test_task_envelope_fields_are_validated(
        self, field: str, value: Any
    ) -> None:
        raw = {"id": "t", "state": "pending", "version": 1, "resumes": [], field: value}
        with pytest.raises(ValueError):
            Task.model_validate(raw)

    def test_task_envelope_accepts_nulls(self) -> None:
        task = Task.model_validate(
            {
                "id": "t",
                "state": "pending",
                "version": 1,
                "resumes": [],
                "attemptCount": None,
                "policyId": None,
                "failureClass": None,
                "nextRetryAt": None,
            }
        )
        assert task.model_dump(by_alias=True, exclude_none=True) == {
            "id": "t",
            "state": "pending",
            "version": 1,
            "resumes": [],
        }


class TestLocalRetryEnvelope:
    async def test_disabled_backend_ignores_retry_decisions(self) -> None:
        network = LocalNetwork()
        _make_task(network, "t")
        acquired = await _acquire(network, "t", 0)

        released = await _release(
            network,
            "t",
            acquired["version"],
            {"policyId": "p", "failureClass": "business", "retryAfter": 0},
        )

        assert "attemptCount" not in released
        assert "attempt_count" not in network._tasks["t"]

    async def test_capability_is_a_typed_gap_until_enabled(self) -> None:
        fallback = LocalNetwork()
        durable = LocalNetwork(retry_accounting=True)

        assert RETRY_ACCOUNTING_CAPABILITY not in (
            await _engine_info(fallback)
        ).capabilities
        assert fallback.missing_capability(RETRY_ACCOUNTING_CAPABILITY) is not None
        assert RETRY_ACCOUNTING_CAPABILITY in (
            await _engine_info(durable)
        ).capabilities
        assert durable.supports(RETRY_ACCOUNTING_CAPABILITY)
        assert durable.missing_capability(RETRY_ACCOUNTING_CAPABILITY) is None

    async def test_release_charges_once_and_plain_release_preserves_envelope(
        self,
    ) -> None:
        clock = ManualClock(1_000)
        network = LocalNetwork(clock=clock, retry_accounting=True)
        _make_task(network, "t")

        first = await _acquire(network, "t", 0)
        charged = await _release(
            network,
            "t",
            first["version"],
            {"policyId": "policy-a", "failureClass": "business", "retryAfter": 2_500},
        )

        assert charged["attemptCount"] == 1
        assert charged["policyId"] == "policy-a"
        assert charged["failureClass"] == "business"
        assert charged["nextRetryAt"] == 3_500

        clock.advance_by_ms(2_500)
        second = await _acquire(network, "t", first["version"])
        assert second["attemptCount"] == 1
        released = await _release(network, "t", second["version"])

        assert released["attemptCount"] == 1
        assert released["policyId"] == "policy-a"
        assert released["nextRetryAt"] == 3_500

    async def test_malformed_decision_is_400_and_writes_nothing(self) -> None:
        network = LocalNetwork(retry_accounting=True)
        _make_task(network, "t")
        acquired = await _acquire(network, "t", 0)
        before = dict(network._tasks["t"])

        with pytest.raises(ServerError) as caught:
            await _release(
                network,
                "t",
                acquired["version"],
                {"policyId": "", "failureClass": "business", "retryAfter": 0},
            )

        assert caught.value.status == 400
        assert network._tasks["t"] == before

    async def test_policy_mismatch_is_typed_and_leaves_task_untouched(self) -> None:
        clock = ManualClock(1_000)
        network = LocalNetwork(clock=clock, retry_accounting=True)
        _make_task(network, "t")
        first = await _acquire(network, "t", 0)
        await _release(
            network,
            "t",
            first["version"],
            {"policyId": "policy-a", "failureClass": "business", "retryAfter": 0},
        )
        second = await _acquire(network, "t", first["version"])
        before = dict(network._tasks["t"])

        with pytest.raises(ServerError) as caught:
            await _release(
                network,
                "t",
                second["version"],
                {"policyId": "policy-b", "failureClass": "business", "retryAfter": 0},
            )

        assert caught.value.status == 409
        assert is_retry_policy_mismatch(caught.value)
        assert retry_policy_mismatch_ids(caught.value) == ("policy-a", "policy-b")
        assert network._tasks["t"] == before

    async def test_acquire_waits_for_next_retry_at(self) -> None:
        clock = ManualClock(1_000)
        network = LocalNetwork(clock=clock, retry_accounting=True)
        _make_task(network, "t", group="g")
        subscription = await network.subscribe("workers.g")
        first = await _acquire(network, "t", 0)
        await _release(
            network,
            "t",
            first["version"],
            {"policyId": "p", "failureClass": "business", "retryAfter": 5_000},
        )

        with pytest.raises(ServerError) as caught:
            await _acquire(network, "t", first["version"])
        assert caught.value.status == 409
        assert len(network._retry_timers) == 1

        clock.advance_by_ms(5_000)
        message = await asyncio.wait_for(subscription.messages.__anext__(), HANG_DEADLINE)
        payload = json.loads(message.data)
        assert payload["data"]["task"] == {"id": "t", "version": first["version"]}
        await subscription.unsubscribe()

    async def test_retry_timers_are_bounded_to_one_per_task(self) -> None:
        clock = ManualClock(0)
        network = LocalNetwork(clock=clock, retry_accounting=True)
        task = {"id": "t", "next_retry_at": 10_000}

        network._schedule_retry_offer(task, 0)
        first_timer = network._retry_timers["t"]
        network._schedule_retry_offer(task, 0)
        await asyncio.sleep(0)

        assert len(network._retry_timers) == 1
        assert first_timer.cancelled() or first_timer.done()
        assert network._retry_timers["t"] is not first_timer
        await network.close()

    async def test_lease_expiry_preserves_the_envelope(self) -> None:
        clock = ManualClock(1_000)
        network = LocalNetwork(clock=clock, retry_accounting=True)
        _make_task(network, "t")
        first = await _acquire(network, "t", 0)
        await _release(
            network,
            "t",
            first["version"],
            {"policyId": "policy-a", "failureClass": "business", "retryAfter": 0},
        )
        second = await _acquire(network, "t", first["version"])
        network._tasks["t"]["lease_expires_at"] = 0

        await network.send(_make_envelope("task.get", {"id": "t"}))

        expired = network._tasks["t"]
        assert expired["state"] == "pending"
        assert expired["attempt_count"] == 1
        assert expired["policy_id"] == "policy-a"
        third = await _acquire(network, "t", second["version"])
        assert third["attemptCount"] == 1
        assert third["policyId"] == "policy-a"


class _ReleaseCapture(LocalNetwork):
    def __init__(self, **kwargs: Any) -> None:
        super().__init__(**kwargs)
        self.releases: list[dict[str, Any]] = []

    async def send(self, envelope: Any) -> Any:
        if envelope.kind == "task.release":
            self.releases.append(dict(envelope.data))
        return await super().send(envelope)


class TestWorkerRetryAccounting:
    @pytest.mark.parametrize("retained", [True, -1, 1.5, "2"])
    async def test_invalid_retained_count_falls_back_to_zero(
        self, retained: Any
    ) -> None:
        network = LocalNetwork(retry_accounting=True)
        worker = Worker(network, "g", "p")

        count, scope = await worker._task_retry_state(
            "t", {"attemptCount": retained}
        )

        assert count == 0
        assert scope == "run-wide"

    async def test_run_wide_release_does_not_sleep_for_policy_delay(
        self, monkeypatch: pytest.MonkeyPatch
    ) -> None:
        network = _ReleaseCapture(retry_accounting=True)
        _make_task(network, "t", "always_fails")

        def always_fails(ctx: Context) -> None:
            raise RuntimeError("boom")

        real_sleep = asyncio.sleep

        async def guarded_sleep(delay: float) -> None:
            if delay > 0:
                raise AssertionError("run-wide retry slept before release")
            await real_sleep(delay)

        monkeypatch.setattr(asyncio, "sleep", guarded_sleep)
        worker = Worker(network, "g", "worker-a")
        worker.register(
            "always_fails",
            always_fails,
            retry=ExponentialRetry(
                max_attempts=2, base_delay_ms=10_000, jitter=False
            ),
        )

        await worker._execute_task("t", 0)

        assert network.releases[-1]["retry"]["retryAfter"] == 10_000

    async def test_replacement_continues_the_count_and_exhausts_at_maximum(
        self,
    ) -> None:
        network = _ReleaseCapture(retry_accounting=True)
        _make_task(network, "t", "always_fails", group="g")
        seen: list[tuple[int, str]] = []

        def always_fails(ctx: Context) -> None:
            seen.append((ctx.retry_attempt, ctx.retry_attempt_scope))
            raise RuntimeError("boom")

        policy = ExponentialRetry(max_attempts=3, base_delay_ms=0, jitter=False)
        first_worker = Worker(network, "g", "worker-one")
        first_worker.register("always_fails", always_fails, retry=policy)
        await first_worker._execute_task("t", 0)

        assert seen == [(0, "run-wide")]
        assert first_worker.retry_attempt("t") == 1
        assert first_worker.retry_attempt_scope("t") == "run-wide"
        assert network.releases[-1]["retry"] == {
            "policyId": retry_policy_id(policy),
            "failureClass": "business",
            "retryAfter": 0,
        }

        second_worker = Worker(network, "g", "worker-two")
        second_worker.register("always_fails", always_fails, retry=policy)
        await second_worker._execute_task("t", network._tasks["t"]["version"])
        assert seen == [(0, "run-wide"), (1, "run-wide")]

        await second_worker._execute_task("t", network._tasks["t"]["version"])

        assert seen == [(0, "run-wide"), (1, "run-wide"), (2, "run-wide")]
        assert len(network.releases) == 2
        assert all("retry" in release for release in network.releases)
        promise = await _promise_get(network, "t")
        assert promise is not None and promise.is_rejected

    async def test_fallback_is_worker_local_and_sends_no_decision(self) -> None:
        network = _ReleaseCapture()
        _make_task(network, "t", "always_fails")
        seen: list[tuple[int, str]] = []

        def always_fails(ctx: Context) -> None:
            seen.append((ctx.retry_attempt, ctx.retry_attempt_scope))
            raise RuntimeError("boom")

        policy = ExponentialRetry(max_attempts=3, base_delay_ms=0, jitter=False)
        first = Worker(network, "g", "worker-one")
        first.register("always_fails", always_fails, retry=policy)
        await first._execute_task("t", 0)

        assert seen == [(0, "worker-local")]
        assert "retry" not in network.releases[-1]

        second = Worker(network, "g", "worker-two")
        second.register("always_fails", always_fails, retry=policy)
        await second._execute_task("t", network._tasks["t"]["version"])

        assert seen[-1] == (0, "worker-local")
        assert "retry" not in network.releases[-1]

    async def test_policy_mismatch_rejects_before_running_user_code(self) -> None:
        network = LocalNetwork(retry_accounting=True)
        _make_task(network, "t", "fn", group="g")
        first_policy = ExponentialRetry(max_attempts=3, base_delay_ms=0, jitter=False)

        def fail(ctx: Context) -> None:
            raise RuntimeError("boom")

        first = Worker(network, "g", "worker-one")
        first.register("fn", fail, retry=first_policy)
        await first._execute_task("t", 0)

        calls: list[int] = []

        def changed(ctx: Context) -> None:
            calls.append(1)

        second = Worker(network, "g", "worker-two")
        second.register(
            "fn",
            changed,
            retry=ExponentialRetry(max_attempts=4, base_delay_ms=0, jitter=False),
        )
        await second._execute_task("t", network._tasks["t"]["version"])

        assert calls == []
        promise = await _promise_get(network, "t")
        assert promise is not None and promise.is_rejected
        assert (promise.value.headers or {}).get(ERROR_HEADER) == (
            RETRY_POLICY_MISMATCH_CODE
        )
        assert JsonCodec().decode(promise.value)["code"] == RETRY_POLICY_MISMATCH_CODE

    async def test_release_mismatch_is_not_swallowed(self) -> None:
        network = LocalNetwork(retry_accounting=True)
        _make_task(network, "t", "fn")
        acquired = await _acquire(network, "t", 0)
        await _release(
            network,
            "t",
            acquired["version"],
            {"policyId": "policy-a", "failureClass": "business", "retryAfter": 0},
        )
        current = await _acquire(network, "t", acquired["version"])
        worker = Worker(network, "g", "worker-a")

        await worker._release_task(
            "t",
            current["version"],
            retry=TaskRetryDecision(
                policy_id="policy-b", failure_class="business", retry_after=0
            ),
        )

        promise = await _promise_get(network, "t")
        assert promise is not None and promise.is_rejected
        assert (promise.value.headers or {}).get(ERROR_HEADER) == (
            RETRY_POLICY_MISMATCH_CODE
        )


class TestRetryStateBounds:
    async def test_retry_release_non_mismatch_conflict_is_fencing(self) -> None:
        class ConflictOnRetryRelease(LocalNetwork):
            async def send(self, envelope: Any) -> Any:
                if envelope.kind == "task.release":
                    raise ServerError(
                        409, "task.release", {"error": "conflict"}
                    )
                return await super().send(envelope)

        network = ConflictOnRetryRelease(retry_accounting=True)
        _make_task(network, "t", "fn")
        acquired = await _acquire(network, "t", 0)
        worker = Worker(network, "g", "p")

        await worker._release_task(
            "t",
            acquired["version"],
            retry=TaskRetryDecision(
                policy_id="p", failure_class="business", retry_after=0
            ),
        )

        promise = await _promise_get(network, "t")
        assert promise is not None and promise.is_pending

    async def test_plain_release_conflict_is_fencing_not_mismatch(self) -> None:
        class MismatchOnPlainRelease(LocalNetwork):
            async def send(self, envelope: Any) -> Any:
                if envelope.kind == "task.release":
                    raise ServerError(
                        409,
                        "task.release",
                        {"code": RETRY_POLICY_MISMATCH_CODE},
                    )
                return await super().send(envelope)

        network = MismatchOnPlainRelease()
        _make_task(network, "t", "fn")
        acquired = await _acquire(network, "t", 0)
        worker = Worker(network, "g", "p")

        await worker._release_task("t", acquired["version"])

        promise = await _promise_get(network, "t")
        assert promise is not None and promise.is_pending

    def test_failed_attempts_set_count_updates_and_evicts(self) -> None:
        attempts = FailedAttempts(capacity=2)
        attempts.set_count("a", 4)
        attempts.set_count("b", 1)
        attempts.set_count("c", 2)

        assert "a" not in attempts
        assert attempts.count("b") == 1
        assert attempts.count("c") == 2
        attempts.set_count("c", 0)
        assert "c" not in attempts

    async def test_retry_scope_cache_is_bounded(self) -> None:
        worker = Worker(LocalNetwork(), "g", "p")

        for index in range(_RETRY_SCOPE_CAPACITY + 5):
            worker._remember_retry_scope(f"task-{index}", "run-wide")

        assert len(worker._retry_scopes) == _RETRY_SCOPE_CAPACITY
        assert "task-0" not in worker._retry_scopes


async def _engine_info(network: LocalNetwork) -> Any:
    from durable_nats_sdk.network import discover_engine

    return await discover_engine(network)


def test_mismatch_error_is_typed() -> None:
    error = RetryPolicyMismatchError("t", 1, "a", "b")
    assert error.task_id == "t"
    assert error.version == 1
    assert error.expected_policy_id == "a"
    assert error.provided_policy_id == "b"
