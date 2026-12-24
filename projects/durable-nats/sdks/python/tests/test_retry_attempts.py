"""Application retry counters versus transport recovery and replacement.

The retry policy budget is worker-local. Transport recovery releases a task
without charging an application failure, and a replacement worker starts with
an empty counter, so the budget is per worker process rather than per run.
"""

from __future__ import annotations

from typing import Any

import httpx
import pytest

from durable_nats_sdk.codec import JsonCodec
from durable_nats_sdk.context import Context
from durable_nats_sdk.durable import _make_envelope, _promise_get
from durable_nats_sdk.local_network import LocalNetwork
from durable_nats_sdk.network import worker_address
from durable_nats_sdk.retry import ExponentialRetry
from durable_nats_sdk.worker import Worker
from tests.test_retry import _make_task, _run_until_settled

pytestmark = pytest.mark.asyncio


async def _deliver(worker: Worker, network: LocalNetwork, task_id: str) -> None:
    """Run one execute delivery at the task's current version."""
    await worker._execute_task(task_id, network._tasks[task_id]["version"])


class TestApplicationRetryBudget:
    async def test_permanent_failure_uses_the_worker_local_counter_and_rejects(self):
        network = LocalNetwork()
        group = "retry-counter-terminal"
        task_id = "t-permanent"
        _make_task(
            network,
            task_id,
            "always_fail",
            [],
            tags={"workflow:target": worker_address(group)},
        )
        seen: list[tuple[int, int]] = []

        def always_fail(ctx: Context) -> None:
            seen.append((ctx.attempt, ctx.retry_attempt))
            raise RuntimeError("permanent boom")

        worker = Worker(network, group, "pid")
        worker.register(
            "always_fail",
            always_fail,
            retry=ExponentialRetry(max_attempts=3, base_delay_ms=1, jitter=False),
        )

        await _run_until_settled(network, worker, group, task_id)

        # max_attempts=3 means the initial execution plus two retries. The
        # legacy ctx.attempt stays 0; ctx.retry_attempt is the local counter.
        assert seen == [(0, 0), (0, 1), (0, 2)]
        assert worker.retry_attempt(task_id) == 0

        promise = await _promise_get(network, task_id)
        assert promise is not None
        assert promise.is_rejected
        assert JsonCodec().decode(promise.value) == "permanent boom"


class TestReplacement:
    async def test_replacement_worker_gets_a_fresh_application_retry_budget(self):
        network = LocalNetwork()
        task_id = "t-replacement"
        _make_task(network, task_id, "flaky", [])
        seen_one: list[tuple[int, int]] = []

        def always_fail(ctx: Context) -> None:
            seen_one.append((ctx.attempt, ctx.retry_attempt))
            raise RuntimeError("boom")

        worker_one = Worker(network, "g", "worker-one")
        worker_one.register(
            "flaky",
            always_fail,
            retry=ExponentialRetry(max_attempts=3, base_delay_ms=1, jitter=False),
        )

        await _deliver(worker_one, network, task_id)
        await _deliver(worker_one, network, task_id)

        assert seen_one == [(0, 0), (0, 1)]
        assert worker_one.retry_attempt(task_id) == 2

        seen_two: list[tuple[int, int]] = []

        def flaky_in_worker_two(ctx: Context) -> str:
            seen_two.append((ctx.attempt, ctx.retry_attempt))
            if ctx.retry_attempt < 2:
                raise RuntimeError("boom")
            return "ok"

        worker_two = Worker(network, "g", "worker-two")
        worker_two.register(
            "flaky",
            flaky_in_worker_two,
            retry=ExponentialRetry(max_attempts=3, base_delay_ms=1, jitter=False),
        )

        await _deliver(worker_two, network, task_id)
        await _deliver(worker_two, network, task_id)
        await _deliver(worker_two, network, task_id)

        # Worker two starts at 0 and runs a full budget of its own. Five total
        # executions happen with max_attempts=3, so the budget is not run-wide.
        assert seen_two == [(0, 0), (0, 1), (0, 2)]
        assert worker_two.retry_attempt(task_id) == 0
        assert worker_one.retry_attempt(task_id) == 2

        promise = await _promise_get(network, task_id)
        assert promise is not None
        assert promise.is_resolved
        assert JsonCodec().decode(promise.value) == "ok"

    async def test_branch_on_retry_attempt_changes_after_replacement(self):
        network = LocalNetwork()
        task_id = "t-branch"
        _make_task(network, task_id, "wf", [])
        branches: list[str] = []

        def wf(ctx: Context) -> None:
            branches.append("fresh" if ctx.retry_attempt == 0 else "retry")
            raise RuntimeError("boom")

        policy = ExponentialRetry(max_attempts=5, base_delay_ms=1, jitter=False)
        worker_one = Worker(network, "g", "worker-one")
        worker_one.register("wf", wf, retry=policy)
        await _deliver(worker_one, network, task_id)
        await _deliver(worker_one, network, task_id)
        assert branches == ["fresh", "retry"]

        worker_two = Worker(network, "g", "worker-two")
        worker_two.register("wf", wf, retry=policy)
        await _deliver(worker_two, network, task_id)

        # Nothing in the journal records this branch. A replacement silently
        # takes the first-execution path again.
        assert branches == ["fresh", "retry", "fresh"]

    async def test_legacy_attempt_is_always_zero_across_replacement(self):
        network = LocalNetwork()
        task_id = "t-legacy-attempt"
        _make_task(network, task_id, "wf", [])
        legacy_attempts: list[int] = []

        def wf(ctx: Context) -> None:
            legacy_attempts.append(ctx.attempt)
            raise RuntimeError("boom")

        policy = ExponentialRetry(max_attempts=5, base_delay_ms=1, jitter=False)
        worker_one = Worker(network, "g", "worker-one")
        worker_one.register("wf", wf, retry=policy)
        await _deliver(worker_one, network, task_id)
        await _deliver(worker_one, network, task_id)

        worker_two = Worker(network, "g", "worker-two")
        worker_two.register("wf", wf, retry=policy)
        await _deliver(worker_two, network, task_id)

        assert legacy_attempts == [0, 0, 0]


class _FailFirstRequest(LocalNetwork):
    def __init__(self, kind: str) -> None:
        super().__init__()
        self.kind = kind
        self.remaining = 1
        self.failures: list[BaseException] = []

    async def send(self, envelope: Any):
        if self.remaining and envelope.kind == self.kind:
            self.remaining -= 1
            error = httpx.ConnectError("engine unreachable")
            self.failures.append(error)
            raise error
        return await super().send(envelope)


class TestTransportRecovery:
    async def test_redelivery_after_transport_failure_does_not_consume_retry_budget(self):
        network = _FailFirstRequest("promise.create")
        group = "retry-transport"
        task_id = "t-transport"
        _make_task(
            network,
            task_id,
            "wf",
            [],
            tags={"workflow:target": worker_address(group)},
        )
        seen: list[tuple[int, int]] = []

        def wf(ctx: Context):
            seen.append((ctx.attempt, ctx.retry_attempt))
            yield ctx.sleep(0)
            return "done"

        worker = Worker(network, group, "pid")
        worker.register(
            "wf",
            wf,
            retry=ExponentialRetry(max_attempts=1, base_delay_ms=1, jitter=False),
        )

        await _run_until_settled(network, worker, group, task_id)

        # The failed request was redelivered by the engine. max_attempts=1
        # would have rejected the task if that failure had consumed the
        # application budget.
        assert len(network.failures) == 1
        assert seen == [(0, 0), (0, 0)]
        assert worker.retry_attempt(task_id) == 0
        assert len(worker._failed_attempts) == 0

        promise = await _promise_get(network, task_id)
        assert promise is not None
        assert promise.is_resolved
        assert JsonCodec().decode(promise.value) == "done"

    async def test_lazy_connection_retries_on_the_next_operation(self, monkeypatch):
        from durable_nats_sdk import network as network_module

        calls: list[str] = []

        class FakeNatsNetwork:
            async def send(self, envelope: Any) -> str:
                return "ok"

        async def fake_connect(url: str, origin: str) -> FakeNatsNetwork:
            calls.append(url)
            if len(calls) == 1:
                raise OSError("engine unreachable")
            return FakeNatsNetwork()

        monkeypatch.setattr(
            network_module.NatsNetwork,
            "connect",
            staticmethod(fake_connect),
        )
        lazy = network_module.LazyNatsNetwork("nats://engine.example", "origin")
        envelope = _make_envelope("promise.get", {"id": "t"})

        with pytest.raises(ConnectionError):
            await lazy.send(envelope)
        assert await lazy.send(envelope) == "ok"
        assert calls == ["nats://engine.example", "nats://engine.example"]
